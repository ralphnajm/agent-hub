"""Keeps what the client reads of recorded sessions, without anything of the machine they ran on.

    scrub.py RECORDED_FOLDER FIXTURE_FOLDER WORK_FOLDER

The sessions ran in a home of their own, so there's no one's data in them but the machine's paths.
The commands an agent offers are cut to a few, as every opening lists them all.
"""
import json, os, pathlib, sys

SOURCE, OUT, WORK = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]), sys.argv[3]
HERE = str(pathlib.Path(__file__).resolve().parent)
KEPT = {"compact", "code-review", "review", "status"}


def clean(value):
    if isinstance(value, dict):
        value = {key: clean(inner) for key, inner in value.items()}
        if "availableCommands" in value:
            value["availableCommands"] = [c for c in value["availableCommands"] if c["name"] in KEPT]
        return value
    if isinstance(value, list):
        return [clean(inner) for inner in value]
    if isinstance(value, str):
        return value.replace(HERE, "/home/user/bin").replace(WORK, "/home/user")
    return value


OUT.mkdir(parents=True, exist_ok=True)
for source in sorted(SOURCE.glob("*.jsonl")):
    lines = [json.dumps(clean(json.loads(line)), separators=(",", ":"), ensure_ascii=False) for line in source.open()]
    text = "\n".join(lines) + "\n"
    for private in (os.path.expanduser("~"), os.environ.get("USER", "\0"), os.uname().nodename):
        if private and private in text:
            sys.exit(f"{source.name} still names {private}")
    (OUT / source.name).write_text(text)
