#!/usr/bin/env python3
"""Checks what the model of Agent Hub's own agent was sent after the app was killed, for check-ui steps.

    check-hub-requests.py <log> <message> [<text of what came after>]
    check-hub-requests.py <log> --summary <text>

The log is the fake model's (`AGENT_HUB_PI_FAKE_LOG`, see `helper/src/fake.ts`): a request a line. The last request
that ends with the user's <message> is the one the app was killed in; the one after it must start with the very same
messages, and what it adds must hold the text.

With --summary, it was killed while it summarized: what's summarized next must be the very same, and the last request
start with the summary and end with a message that holds the text.
"""

import json
import sys


def text(message):
    content = message["content"]
    return content if isinstance(content, str) else "".join(block.get("text", "") for block in content)


def summary(requests, wanted):
    # A summary's request is made as it's sent, so its time differs: what it says is compared.
    asked = [[text(message) for message in sent] for sent in requests if text(sent[-1]).startswith("<conversation>")]
    if len(asked) != 2 or asked[0] != asked[1]:
        sys.exit(f"{len(asked)} summaries were asked for, or not of the same conversation")
    sent = [message for message in requests[-1] if message["role"] != "system"]
    if "Summary: it went well." not in text(sent[0]):
        sys.exit(f"the last request doesn't start with the summary: {text(sent[0])[:300]}")
    if wanted not in text(sent[-1]):
        sys.exit(f"the last message doesn't hold {wanted!r}: {text(sent[-1])[:300]}")


def main(path, wanted, added_text=""):
    with open(path, encoding="utf-8") as log:
        requests = [json.loads(line)["messages"] for line in log]
    if wanted == "--summary":
        return summary(requests, added_text)
    ends = [at for at, sent in enumerate(requests) if sent[-1]["role"] == "user" and text(sent[-1]) == wanted]
    if not ends:
        sys.exit(f"no request ends with {wanted!r}")
    if ends[-1] + 1 == len(requests):
        sys.exit(f"nothing was sent after {wanted!r}")
    before, after = requests[ends[-1]], requests[ends[-1] + 1]
    if after[: len(before)] != before:
        at = next((at for at, (one, two) in enumerate(zip(before, after)) if one != two), len(after))
        sys.exit(f"message {at} of {len(before)} is sent differently: {json.dumps(before[at])[:300]} became "
                 f"{json.dumps(after[at])[:300] if at < len(after) else 'nothing'}")
    added = json.dumps(after[len(before):])
    if added_text not in added:
        sys.exit(f"what was added doesn't hold {added_text!r}: {added[:500]}")
    return None


if __name__ == "__main__":
    main(*sys.argv[1:])
