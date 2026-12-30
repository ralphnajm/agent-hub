#!/bin/bash
# Starts each adapter and has it answer `initialize` with version 2 of ACP, with
# neither Node nor Bun to be found: its PATH holds only what the stand-ins for
# Claude Code and Codex need, its home is empty, and the folder it runs in has a
# bunfig.toml, a .env, a package.json and an SDK that must do nothing.
#
# Claude's adapter gets the Claude Agent SDK as the app gives it, in a folder of its own, fetched
# and checked by fetch-sdk.sh. Without it, or with another version, the adapter must end at once
# with 78, while Codex's never needs it. None of the SDK's code may be in the program, or anywhere
# in the AppImage. Offline this works once the SDK has been fetched, and fails before.
#
#   adapters/check.sh <agent-hub-acp or AppImage>
#
# CLAUDE_CODE_EXECUTABLE and CODEX_PATH run a real agent instead of a stand-in.
set -euo pipefail
program=$(realpath -- "$1")
here=$(cd "$(dirname "$0")" && pwd)
shipped=$program
stage=$(mktemp -d "${TMPDIR:-/tmp}/agent-hub-adapters-check.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
cd "$stage"
if [[ $program = *.AppImage ]]; then
    "$program" --appimage-extract > /dev/null
    shipped="$stage/squashfs-root"
    program="$shipped/usr/bin/agent-hub-acp"
fi

"$here/fetch-sdk.sh" "$stage/sdk"
while IFS= read -r string; do
    # The SDK's update may have changed them, and then they'd find nothing.
    grep -qaF -- "$string" sdk/sdk.mjs || { echo "sdk-strings.txt: the SDK no longer has '$string'" >&2; exit 1; }
done < "$here/sdk-strings.txt"
if found=$(grep -rlaF -f "$here/sdk-strings.txt" -- "$shipped"); then
    echo "Code of Anthropic's Claude Agent SDK, which we don't pass on, is in: $found" >&2
    exit 1
fi

mkdir -p path repo home
ln -s "$(command -v bash)" path/bash
printf 'preload = ["./preload.ts"]\n' > repo/bunfig.toml
printf 'await Bun.write("preloaded", "");\n' > repo/preload.ts
printf 'CLAUDE_CODE_EXECUTABLE=/dotenv\nCODEX_PATH=/dotenv\nCLAUDE_AGENT_ACP_PROTOCOL=1\nAGENT_HUB_CLAUDE_SDK=%s\n' "$stage/sdk" > repo/.env
printf '{"imports":{"#sdk":"./preload.ts"},"type":"commonjs"}\n' > repo/package.json
mkdir -p repo/node_modules/@anthropic-ai/claude-agent-sdk
printf '{"name":"@anthropic-ai/claude-agent-sdk","version":"0.0.1","main":"sdk.mjs"}\n' \
    > repo/node_modules/@anthropic-ai/claude-agent-sdk/package.json
cp repo/preload.ts repo/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs
cp -R repo/node_modules/@anthropic-ai/claude-agent-sdk other-sdk
cp -R sdk broken-sdk
printf 'export {};\n' > broken-sdk/sdk.mjs

# Claude's adapter only asks `claude` whether it's signed in. Codex's starts `codex app-server`
# at once and passes `initialize` on to it.
printf '#!%s\nexit 1\n' "$stage/path/bash" > claude
cat > codex <<END
#!$stage/path/bash
while IFS= read -r line; do
    [[ \$line =~ \"id\":([0-9]+) ]] || continue
    if [[ \$line = *'"method":"initialize"'* ]]; then
        answer='"result":{"userAgent":"codex/0.180.0","codexHome":"$stage/home","platformFamily":"unix","platformOs":"linux"}'
    else
        answer='"error":{"code":-32601,"message":"not in the stand-in"}'
    fi
    printf '{"id":%s,%s}\n' "\${BASH_REMATCH[1]}" "\$answer"
done
END
chmod +x claude codex

# Each adapter runs in a process group of its own, so that nothing of it is left however this ends.
set -m
adapter=""
trap '[[ -z $adapter ]] || kill -KILL -- "-$adapter" 2> /dev/null || true; rm -rf -- "$stage"' EXIT

# Tries a command ten times a second, for up to $1 seconds.
within() {
    local tries=$(($1 * 10))
    shift
    until "$@"; do
        ((tries-- > 0)) || return 1
        sleep 0.1
    done
}
answered() { [[ -s "$stage/$agent.out" && -z $(tail -c 1 "$stage/$agent.out") ]]; }
ended() { ! kill -0 "$adapter" 2> /dev/null; }
fail() {
    echo "agent-hub-acp $agent $1" >&2
    cat "$stage/$agent.out" "$stage/$agent.err" >&2
    exit 1
}

# Starts the adapter of $1 with the SDK's folder $2, or without one.
launch() {
    agent=$1
    rm -f "$agent.in"
    mkfifo "$agent.in"
    (cd repo && exec env -i PATH="$stage/path" HOME="$stage/home" \
        CLAUDE_CODE_EXECUTABLE="${CLAUDE_CODE_EXECUTABLE:-$stage/claude}" CODEX_PATH="${CODEX_PATH:-$stage/codex}" \
        ${2:+AGENT_HUB_CLAUDE_SDK="$2"} "$program" "$agent") < "$agent.in" > "$agent.out" 2> "$agent.err" &
    adapter=$!
    # The only writing end, so the adapter's input ends when it's closed.
    exec 3> "$agent.in"
}

answers() {
    local status=0
    launch "$@"
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":2,"capabilities":{},"info":{"name":"agent-hub","version":"0"}}}' >&3
    within 30 answered || fail "didn't answer initialize"
    [[ $(head -n 1 "$agent.out") = *'"id":1,"result":'*'"protocolVersion":2,'* ]] || fail "didn't answer with version 2"
    exec 3>&-
    within 15 ended || fail "still runs 15 s after its input closed"
    wait "$adapter" || status=$?
    ((status == 0)) || fail "ended with $status once its input closed"
    adapter=""
}

# $1 is the SDK's folder, and $2 what the error says of it.
refuses() {
    local status=0
    launch claude "$1"
    within 15 ended || fail "still runs with the SDK's folder '$1'"
    exec 3>&-
    wait "$adapter" || status=$?
    ((status == 78)) || fail "ended with $status instead of 78 with the SDK's folder '$1'"
    [[ ! -s claude.out && $(< claude.err) = *"$2"* ]] || fail "didn't say '$2' with the SDK's folder '$1'"
    adapter=""
}

answers claude "$stage/sdk"
answers codex
refuses "" "doesn't name its folder"
refuses "$stage/none" "isn't in $stage/none"
refuses node_modules/@anthropic-ai/claude-agent-sdk "isn't an absolute path"
refuses "$stage/other-sdk" "has @anthropic-ai/claude-agent-sdk 0.0.1"
refuses "$stage/broken-sdk" "has no deleteSession"
[[ ! -e repo/preloaded ]] || { echo "agent-hub-acp ran something of the repo's" >&2; exit 1; }
echo "agent-hub-acp answers for Claude Code and Codex without Node or Bun, and has none of the Claude Agent SDK"
