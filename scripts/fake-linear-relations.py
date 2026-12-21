#!/usr/bin/env python3
"""Adds what the mutations of fake-linear-mutation.py made (relations, subscribers) to the issues
of a recorded answer, as Linear would show them. Reads the answer (body, then the status line)
on stdin and writes it back."""
import json
import pathlib
import sys

state = pathlib.Path(sys.argv[1])
body, _, status = sys.stdin.read().strip().rpartition("\n")
data = json.loads(body)
for node in data["data"]["issues"]["nodes"]:
    relations = node["inverseRelations"]["nodes"]
    for marker in sorted(state.glob("linear-relation-*")):
        fields = json.loads(marker.read_text())
        if fields["relatedIssueId"] == node["id"]:
            relations.append({"type": "blocks", "issue": {"id": fields["issueId"]}})
    subscribers = node["subscribers"]["nodes"]
    for marker in sorted(state.glob("linear-subscriber-*")):
        fields = json.loads(marker.read_text())
        if fields["issue"] == node["id"] and not any(user["id"] == fields["user"] for user in subscribers):
            subscribers.append({"id": fields["user"]})
    for user in [user for user in subscribers if (state / f"linear-unsubscribed-{node['id']}-{user['id']}").exists()]:
        subscribers.remove(user)
print(json.dumps(data))
print(status, end="")
