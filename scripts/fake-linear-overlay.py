#!/usr/bin/env python3
"""Applies what edits sent to an issue (the overlay the fake mutations keep) to an answer read from stdin.

A second argument is the workflow states' fixture, which a state that was sent is looked up in."""
import json
import pathlib
import sys

overlay_path = pathlib.Path(sys.argv[1])
body, _, status = sys.stdin.read().rpartition("\n")
if overlay_path.exists():
    overlay = json.loads(overlay_path.read_text())
    answer = json.loads(body)
    for node in answer["data"]["issues"]["nodes"]:
        sent = overlay.get(node["id"], {})
        if "description" in sent:
            node["description"] = sent["description"]
        if sent.get("addedLabelIds") or sent.get("removedLabelIds"):
            had = [i for i in node.get("labelIds", []) if i not in sent.get("removedLabelIds", [])]
            node["labelIds"] = had + [i for i in sent.get("addedLabelIds", []) if i not in had]
        if "stateId" in sent:
            states = json.loads(pathlib.Path(sys.argv[2]).read_text())["data"]["workflowStates"]["nodes"]
            state = next(state for state in states if state["id"] == sent["stateId"])
            node["state"] = {key: state[key] for key in ("id", "name", "type", "color")}
        if "assigneeId" in sent:
            node["assignee"] = {"id": sent["assigneeId"]} if sent["assigneeId"] else None
        if "estimate" in sent:
            node["estimate"] = sent["estimate"]
        if "projectMilestoneId" in sent:
            node["projectMilestone"] = {"id": sent["projectMilestoneId"]} if sent["projectMilestoneId"] else None
        if "projectId" in sent:
            node["project"] = {"id": sent["projectId"]} if sent["projectId"] else None
    body = json.dumps(answer)
print(body)
print(status, end="")
