# What the fakes answer

`usage.json` and `usage-limit.json`: no ChatGPT account was used to record them.
Each is the shape the Codex CLI's source reads (`openai/codex`:
`codex-api/src/rate_limits.rs`, `api_bridge.rs`, the backend client's rate limit
models) and pi's provider parses, with made-up values. Replace one with a
recorded answer, without the account's email and ids, when there is one.

`search-chatgpt.json` is a real answer of `codex/alpha/search`, recorded on
2026-12-23 for a search of public pages, its text cut short and its encrypted
part removed. The request and answer hold nothing of the account.

`search-claude.jsonl` is a real `claude -p` search (Claude Code 2.1.357, Haiku,
only `WebSearch`), recorded the same day. Ids, costs and the account's own usage
fields are left out and the texts cut short.
