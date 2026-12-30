# ACP fixtures

Real ACP v2 sessions, one folder per version of the ACP adapter: `claude-agent-acp-0.120.1` ran
Claude Code 2.1.358 and `codex-acp-2.18.0` ran Codex 0.180.0. `tests/fixtures.rs` plays them through
the client. A line is `{"to": …}` for what went to the agent, `{"from": …}` for what came from it, or
`{"restart": true}` where a new process starts. Both directions count: the client has to write what the
recording wrote.

| File | Session |
|---|---|
| `turn.jsonl` | Opens with a model, effort, mode, system prompt, extra folder and MCP server; a reply, one with thinking, then each setting changed |
| `tools.jsonl` | A command and an MCP tool, each asked about and allowed, then a command refused |
| `edit.jsonl` | A file edit without asking (Claude Code reads the file first; Codex adds another file too) |
| `edit-asks.jsonl` | Codex: an edit outside the folder, refused |
| `failed-command.jsonl` | Codex: a command that exits with 3 |
| `read.jsonl` | Claude Code: a file read |
| `plan.jsonl` | The agent's plan (Codex offers its tool for it only with `tools.update_plan` in its settings) |
| `question.jsonl` | Claude Code: two questions, one with several picks and words of the user's own |
| `errors.jsonl` | A request the API refused, one the plan's limit refused, then one that goes |
| `interrupt.jsonl` | A turn stopped, and another |
| `steer.jsonl` | A message during a turn; on Claude Code another, taken back |
| `background.jsonl` | A command left running, which wakes Claude Code when it ends and not Codex |
| `subagent.jsonl` | Claude Code: a subagent that reads a file |
| `resume.jsonl` | A turn, then another in a new process |
| `rewind.jsonl` | Three turns, then back to before the second in a new process |
| `compact.jsonl` | `/compact` between turns |
| `image.jsonl` | A message with an image |

No one's sign-in, plan or settings were used. `record.py` runs the installed agent in a fresh home
against `model.py`, a stand-in for the models' APIs on this machine, which picks what to do by a word
in the message (`DO-EDIT`). The replies are therefore made up, while the ACP traffic is the adapters'
own. What a real plan and sign-in send may differ.

To record, install the adapters somewhere outside the repository, without their bundled agents:

```sh
npm install --ignore-scripts --omit=optional @agentclientprotocol/claude-agent-acp@0.120.1
npm install --ignore-scripts --omit=optional @agentclientprotocol/codex-acp@2.18.0
A=<that folder>/node_modules/@agentclientprotocol
python3 record.py claude $A/claude-agent-acp/dist/index.js "$(realpath "$(which claude)")" /tmp/ar-acp /tmp/recorded/claude
python3 scrub.py /tmp/recorded/claude claude-agent-acp-<version> /tmp/ar-acp
```

And the same with `codex`. Session names after the folders record only those. `scrub.py` cuts the
machine's paths and most of the commands an agent offers, and stops if the user's or the machine's name is left.
Look over the result before committing it.
