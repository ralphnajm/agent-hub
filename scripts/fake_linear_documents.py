#!/usr/bin/env python3
"""The documents of the stand-in for Linear: the recorded ones, with what was sent to them since.

Run by fake-curl.sh for a read (its operation, the stage, the state folder and the fixtures, with the request on
standard input), and used by fake-linear-mutation.py for what changes one."""
import datetime
import json
import pathlib
import re
import sys


def now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


class Documents:
    def __init__(self, state, fixtures):
        self.fixtures = pathlib.Path(fixtures)
        self.path = pathlib.Path(state) / "linear-documents.json"
        # Only what was sent here since the recorded answers.
        self.sent = json.loads(self.path.read_text()) if self.path.exists() else {}

    def recorded(self, name):
        answer = json.loads((self.fixtures / name).read_text())
        return {node["id"]: node for node in answer["data"]["documents"]["nodes"]}

    def all(self):
        return {**self.recorded("documents.json"), **self.sent}

    def change(self, key, **fields):
        """Changes a document (or makes it) and answers with it, as Linear writes its text."""
        node = {**self.all().get(key, {}), **fields, "updatedAt": now()}
        node["content"] = re.sub(r"(?m)^(\s*)- ", r"\1* ", node["content"]).strip("\n")
        self.sent[key] = node
        self.path.write_text(json.dumps(self.sent))
        return node


if __name__ == "__main__":
    operation, stage, state, fixtures = sys.argv[1:]
    documents = Documents(state, fixtures)
    line = next(line for line in sys.stdin if line.startswith("data = "))
    asked = json.loads(json.loads(line.removeprefix("data = ")))["variables"]["filter"]
    if operation == "Documents":
        nodes = [node for node in documents.all().values() if not node["archivedAt"]]
    elif operation == "DocumentsById":
        nodes = [node for key, node in documents.all().items() if key in asked["id"]["in"]]
    else:
        # Linear `updated` says one was changed there; what was sent comes back as any change does.
        nodes = list({**(documents.recorded("documents_updated.json") if stage == "updated" else {}), **documents.sent}.values())
    info = {"hasNextPage": False, "endCursor": None}
    print(json.dumps({"data": {"documents": {"nodes": nodes, "pageInfo": info}}}))
    print(200, end="")
