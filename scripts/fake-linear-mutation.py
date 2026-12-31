#!/usr/bin/env python3
"""Fixture replies for Linear mutations, with the supplied comment ID echoed back."""
import json
import pathlib
import sys
import uuid

sys.dont_write_bytecode = True

from fake_linear_documents import Documents, now  # noqa: E402

operation, mode, state_path, fixtures_path = sys.argv[1:]
state = pathlib.Path(state_path)
fixtures = pathlib.Path(fixtures_path)
line = next(line for line in sys.stdin if line.startswith("data = "))
variables = json.loads(json.loads(line.removeprefix("data = ")))["variables"]


def reply(data, status=200):
    print(json.dumps(data))
    print(status, end="")


def is_reply(comment):
    """Whether Linear has the comment as a reply: one sent before, or a recorded one."""
    marker = state / f"linear-comment-{comment}"
    if marker.exists():
        return bool(json.loads(marker.read_text()).get("parentId"))
    recorded = json.loads((fixtures / "issue_comments_replies.json").read_text())["data"]["comments"]["nodes"]
    return any(node["id"] == comment and node["parentId"] for node in recorded)


def fixture(name, status=200):
    reply(json.loads((fixtures / name).read_text()), status)


with (state / "linear-mutations.jsonl").open("a") as log:
    print(json.dumps({"operation": operation, "variables": variables}), file=log)

if operation == "FileUpload":
    # `reject-upload` refuses it; the other switches are for what's sent afterwards.
    if mode == "reject-upload":
        fixture("mutation_rejected.json", 403)
    else:
        number = 1 + len(list(state.glob("linear-file-*")))
        (state / f"linear-file-{number}").write_text(variables["filename"])
        reply({"data": {"fileUpload": {"success": True, "uploadFile": {
            "uploadUrl": f"https://uploads.linear.test/put/{number}",
            "assetUrl": f"https://uploads.linear.app/fixture/{number}/{variables['filename']}",
            "headers": [{"key": "x-goog-content-length-range", "value": f"{variables['size']},{variables['size']}"}],
        }}}})
elif mode == "reject":
    fixture("mutation_rejected.json", 403)
elif mode == "down":
    reply({}, 503)
elif mode == "limited":
    print((fixtures / "ratelimited.json").read_text().rstrip())
    print("retry-after:17\n429", end="")
elif operation == "IssueUpdate":
    if variables["input"].get("title") == "Sent from Agent Hub":
        (state / "linear-title-sent").touch()
    # What the issue is said to be afterwards: its estimate, project and milestone are echoed by
    # the next read of it (fake-linear-overlay.py), as Linear would, and its description.
    # (Real Linear keeps what was sent; the recorded answer would put the old text back.)
    echoed = {"description", "estimate", "projectMilestoneId", "projectId", "addedLabelIds", "removedLabelIds"}
    stage = state / "linear-stage"
    if stage.exists() and stage.read_text().strip() == "triage":
        echoed |= {"stateId", "assigneeId"}
    sent = {k: v for k, v in variables["input"].items() if k in echoed}
    if sent:
        overlay = state / "linear-issue-overlay.json"
        kept = json.loads(overlay.read_text()) if overlay.exists() else {}
        issue = kept.setdefault(variables["id"], {})
        # Labels add up over the edits: what was put on and taken off so far.
        for gained, lost in (("addedLabelIds", "removedLabelIds"), ("removedLabelIds", "addedLabelIds")):
            ids = sent.pop(gained, [])
            issue[lost] = [i for i in issue.get(lost, []) if i not in ids]
            issue[gained] = sorted(set(issue.get(gained, []) + ids))
        issue.update(sent)
        overlay.write_text(json.dumps(kept))
    fixture("issue_update.json")
elif operation == "CommentUpdate":
    fixture("comment_update.json")
elif operation == "CommentCreate":
    fields = variables["input"]
    comment = fields["id"]
    assert uuid.UUID(comment).version == 4
    marker = state / f"linear-comment-{comment}"
    node = {"id": comment, "url": f"https://linear.app/example/issue/WW-1#comment-{comment}"}
    parent = fields.get("parentId")
    if marker.exists():
        fixture("comment_duplicate.json", 400)
    elif parent and is_reply(parent):
        # A reply names the first comment of its thread, never another reply.
        fixture("mutation_rejected.json", 400)
    else:
        marker.write_text(json.dumps({**node, "issue": {"id": fields["issueId"]}, "parentId": parent}))
        if mode == "lose-ack":
            print("curl: (28) The fixture lost the acknowledgement", file=sys.stderr)
            sys.exit(28)
        reply({"data": {"commentCreate": {"success": True, "comment": node}}})
elif operation == "IssueCreate":
    fields = variables["input"]
    issue = fields["id"]
    assert uuid.UUID(issue).version == 4
    marker = state / f"linear-issue-{issue}"
    node = json.loads((fixtures / "issue_create.json").read_text())["data"]["issueCreate"]["issue"]
    node["id"] = issue
    node["identifier"] = f"WW-{77 + len(list(state.glob('linear-issue-*')))}"
    node["url"] = f"https://linear.app/example/issue/{node['identifier']}"
    node["team"] = {"id": fields["teamId"]}
    # Linear answers with what was sent: the estimate and the milestone of its project.
    node["estimate"] = fields.get("estimate")
    node["projectMilestone"] = {"id": fields["projectMilestoneId"]} if fields.get("projectMilestoneId") else None
    node["project"] = {"id": fields["projectId"]} if fields.get("projectId") else None
    if marker.exists():
        fixture("issue_create_duplicate.json", 400)
    else:
        marker.write_text(json.dumps(node))
        if mode == "lose-ack":
            print("curl: (28) The fixture lost the acknowledgement", file=sys.stderr)
            sys.exit(28)
        reply({"data": {"issueCreate": {"success": True, "issue": node}}})
elif operation == "FindIssue":
    marker = state / f"linear-issue-{uuid.UUID(variables['id'])}"
    reply({"data": {"issue": json.loads(marker.read_text())}})
elif operation == "IssueArchive":
    fixture("issue_archive.json")
elif operation == "IssueUnarchive":
    fixture("issue_unarchive.json")
elif operation == "IssueRelationCreate":
    fields = variables["input"]
    assert uuid.UUID(fields["id"]).version == 4
    assert fields["type"] == "blocks"
    marker = state / f"linear-relation-{fields['id']}"
    if marker.exists():
        fixture("issue_relation_create_duplicate.json", 400)
    else:
        marker.write_text(json.dumps(fields))
        if mode == "lose-ack":
            print("curl: (28) The fixture lost the acknowledgement", file=sys.stderr)
            sys.exit(28)
        fixture("issue_relation_create.json")
elif operation == "IssueRelations":
    # What blocks the issue: the relations created before (blockers by their issue id).
    nodes = []
    for marker in sorted(state.glob("linear-relation-*")):
        fields = json.loads(marker.read_text())
        if fields["relatedIssueId"] == variables["id"]:
            nodes.append({"id": marker.name.removeprefix("linear-relation-"), "type": "blocks", "issue": {"id": fields["issueId"]}})
    reply({"data": {"issue": {"inverseRelations": {"nodes": nodes}}}})
elif operation == "IssueRelationDelete":
    (state / f"linear-relation-{variables['id']}").unlink(missing_ok=True)
    fixture("issue_relation_delete.json")
elif operation == "IssueSubscribe":
    (state / f"linear-unsubscribed-{variables['id']}-{variables['userId']}").unlink(missing_ok=True)
    (state / f"linear-subscriber-{variables['id']}-{variables['userId']}").write_text(
        json.dumps({"issue": variables["id"], "user": variables["userId"]})
    )
    fixture("issue_subscribe.json")
elif operation == "IssueUnsubscribe":
    (state / f"linear-subscriber-{variables['id']}-{variables['userId']}").unlink(missing_ok=True)
    (state / f"linear-unsubscribed-{variables['id']}-{variables['userId']}").touch()
    fixture("issue_unsubscribe.json")
elif operation == "FindComment":
    marker = state / f"linear-comment-{uuid.UUID(variables['id'])}"
    reply({"data": {"comment": json.loads(marker.read_text())}})
elif operation == "ProjectCreate":
    fields = variables["input"]
    project = fields["id"]
    assert uuid.UUID(project).version == 4
    assert fields["teamIds"], "Linear requires a team"
    marker = state / f"linear-project-{project}"
    node = json.loads((fixtures / "project_create.json").read_text())["data"]["projectCreate"]["project"]
    node["id"] = project
    node["name"] = fields["name"]
    node["content"] = fields.get("content", "")
    node["url"] = f"https://linear.app/example/project/{project}"
    if marker.exists():
        fixture("project_create_duplicate.json", 400)
    else:
        marker.write_text(json.dumps(node))
        if mode == "lose-ack":
            print("curl: (28) The fixture lost the acknowledgement", file=sys.stderr)
            sys.exit(28)
        reply({"data": {"projectCreate": {"success": True, "project": node}}})
elif operation == "FindProject":
    marker = state / f"linear-project-{uuid.UUID(variables['id'])}"
    reply({"data": {"project": json.loads(marker.read_text())}})
elif operation == "ProjectEdit":
    fixture("project_edit.json")
elif operation == "ProjectDelete":
    fixture("project_delete.json")
elif operation == "ProjectUnarchive":
    fixture("project_unarchive.json")
elif operation == "ProjectUpdatePost":
    fields = variables["input"]
    update = fields["id"]
    assert uuid.UUID(update).version == 4
    marker = state / f"linear-project-update-{update}"
    node = {"id": update, "url": f"https://linear.app/example/project/{fields['projectId']}/updates#{update}"}
    if marker.exists():
        fixture("project_create_duplicate.json", 400)
    else:
        marker.write_text(json.dumps({**node, "project": {"id": fields["projectId"]}}))
        if mode == "lose-ack":
            print("curl: (28) The fixture lost the acknowledgement", file=sys.stderr)
            sys.exit(28)
        reply({"data": {"projectUpdateCreate": {"success": True, "projectUpdate": node}}})
elif operation == "FindProjectUpdate":
    marker = state / f"linear-project-update-{uuid.UUID(variables['id'])}"
    reply({"data": {"projectUpdate": json.loads(marker.read_text())}})
elif operation == "ProjectUpdateEdit":
    fixture("project_update_edit.json")
elif operation == "ProjectUpdateArchive":
    fixture("project_update_archive.json")
elif operation == "ProjectUpdateUnarchive":
    fixture("project_update_unarchive.json")
elif operation == "DocumentCreate":
    fields = variables["input"]
    documents = Documents(state, fixtures)
    assert uuid.UUID(fields["id"]).version == 4
    assert fields["projectId"], "a document made here is in a project"
    if fields["id"] in documents.all():
        fixture("document_create_duplicate.json", 400)
    else:
        me = json.loads((fixtures / "reference.json").read_text())["data"]["viewer"]["id"]
        node = documents.change(
            fields["id"], id=fields["id"], url=f"https://linear.app/example/document/{fields['id']}",
            title=fields["title"], content=fields["content"], project={"id": fields["projectId"]}, createdAt=now(),
            archivedAt=None, trashed=False, creator={"id": me}, updatedBy={"id": me},
        )
        if mode == "lose-ack":
            print("curl: (28) The fixture lost the acknowledgement", file=sys.stderr)
            sys.exit(28)
        reply({"data": {"documentCreate": {"success": True, "document": node}}})
elif operation == "FindDocument":
    reply({"data": {"document": Documents(state, fixtures).all().get(variables["id"])}})
elif operation == "DocumentUpdate":
    assert variables["input"].get("content", "text").strip(), "Linear ignores an empty text"
    node = Documents(state, fixtures).change(variables["id"], **variables["input"])
    reply({"data": {"documentUpdate": {"success": True, "document": node}}})
elif operation in ("DocumentDelete", "DocumentUnarchive"):
    gone = operation == "DocumentDelete"
    node = Documents(state, fixtures).change(variables["id"], archivedAt=now() if gone else None, trashed=gone)
    reply({"data": {"documentDelete" if gone else "documentUnarchive": {"success": True, "entity": node}}})
