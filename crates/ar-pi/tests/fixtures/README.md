# Helper fixtures

Turns of the real helper (`helper/`) on its fake model, one folder per pi version, as
`record.py` writes them. `tests/fixtures.rs` replays them through the adapter.

| File | Turn |
|---|---|
| `reply.jsonl` | A reply |
| `think.jsonl` | Thinking, then a reply |
| `bash.jsonl`, `read.jsonl` | A tool call and its result |
| `fail.jsonl` | The model fails |
| `steer.jsonl` | A message sent during a tool call, taken in after it |
| `recall.jsonl` | The same, asked back before it was taken in |
| `stop.jsonl` | Stopped during a tool call |

Record them again when the helper's messages or its pi change:

```sh
scripts/build-helper.sh
python3 crates/ar-pi/tests/fixtures/record.py target/helper/bin/agent-hub-pi crates/ar-pi/tests/fixtures/<pi version>
```
