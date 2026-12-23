# The README's screenshots, of a made-up project: a bot leading work on a small
# books API, its board and a review. Not a check; docs/development.md says how to run it.
# setup: git config --global user.name "Alex Morgan" && git config --global user.email alex@example.com
# setup: shelf="$(dirname "$REPO")/shelf" && "$ROOT/scripts/demo-repo.sh" "$shelf" && git -C "$shelf" checkout -qb search-and-paging && git -C "$shelf" add -A && git -C "$shelf" commit -qm "Search and page through books" && sed -i "s|$REPO\"|$shelf\"|g" "$XDG/config/agent-hub/settings.json"
# setup: mkdir -p "$XDG/data/agent-hub/bots/ada/memory" && printf '%s' '{"version":3,"id":"ada","name":"Ada","agent":"claude","access":"all","thread":"19d0000000a-1-0","created":0}' > "$XDG/data/agent-hub/bots/ada/bot.json" && printf 'Lead the work on Shelf.' > "$XDG/data/agent-hub/bots/ada/instructions.md"
# setup: python3 "$ROOT/scripts/seed-thread.py" "$XDG" "$XDG/data/agent-hub/bots/ada" 19d0000000a-1-0 "People want to search their shelf and share it with friends. Can you get that built?" "" idle "$(cat "$ROOT/scripts/demo/readme.md")"
# setup: python3 "$ROOT/scripts/seed-thread.py" "$XDG" "$(dirname "$REPO")/shelf" 19e0000000d-1-0 "Search and paging"
# args: 
click Conversations
click Search and paging
text Message Claude Code
sh python3 scripts/mcp-call.py "Search and paging" task_create '{"title":"Search and page through books","priority":"high"}'
sh python3 scripts/mcp-call.py "Search and paging" task_attach '{"id":"t1","executing":true}' in_development
sh python3 scripts/mcp-call.py "Search and paging" pull_request_open '{"target":"main","title":"Search and page through books","summary":"`GET /books` now takes `q` to search titles and authors, and `limit` and `offset` to page through the results.\n\n- Both columns are indexed, so search stays fast on a big shelf\n- The response has the total, so a client can show how many pages there are\n- Tests cover paging and searching by author"}' "on AH-1"
sh S="$(dirname "$REPO")/shelf"; new() { python3 scripts/mcp-call.py "Search and paging" task_create "$1"; }; new "{\"title\":\"Share a shelf with a public link\",\"purpose\":\"Stay busy until stopped.\",\"priority\":\"high\",\"repo\":\"$S\",\"assignee\":\"claude\"}" && new "{\"title\":\"Import books by ISBN\",\"purpose\":\"Stay busy until stopped.\",\"repo\":\"$S\",\"assignee\":\"claude\"}" && new "{\"title\":\"Public page for a shared shelf\",\"repo\":\"$S\"}" && new "{\"title\":\"Export a shelf as CSV\",\"repo\":\"$S\"}" && new "{\"title\":\"Show book covers\",\"repo\":\"$S\"}" && new "{\"title\":\"Rate books out of five\",\"repo\":\"$S\",\"priority\":\"low\"}" && new "{\"title\":\"Sort by author or date added\",\"repo\":\"$S\"}" && new "{\"title\":\"Move to Postgres\",\"repo\":\"$S\",\"priority\":\"low\"}" && new "{\"title\":\"Limit requests per minute\",\"repo\":\"$S\"}"
sh for n in 1 2 3 4 5 8 10; do python3 scripts/mcp-call.py "Search and paging" task_assign "{\"id\":\"t$n\",\"assignee\":\"bot:ada\"}" || exit; done
sh for n in 5 10; do python3 scripts/mcp-call.py "Search and paging" task_update "{\"id\":\"t$n\",\"status\":\"done\"}" || exit; done
sh for n in 7 9; do python3 scripts/mcp-call.py "Search and paging" task_update "{\"id\":\"t$n\",\"status\":\"backlog\"}" || exit; done
sh python3 scripts/mcp-call.py "Search and paging" task_update '{"id":"t4","add_blocked_by":["t2"]}'
sh for n in 2 3; do python3 scripts/mcp-call.py "Search and paging" task_update "{\"id\":\"t$n\",\"status\":\"in_development\"}" || exit; done
click Ada
item I split it into tickets
text 2 tasks running
move 1000 700
wait 1500
shot bot
click Tickets
text All tickets
click All tickets
click Display options
click Board
key Escape
wait 1500
shot board
click Pull requests
click PR-1 Search and page through books
text Files
wait 1000
shot overview
click Files
settled
shot review
