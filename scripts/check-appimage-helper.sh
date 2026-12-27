#!/bin/bash
# Runs a turn of the Hub agent's helper out of an AppImage, on its fake model,
# with neither Node nor Bun to be found: its PATH holds only the few commands the
# turn needs, and the folder it runs in has a bunfig.toml and a .env that must
# do nothing. No model is called and no display is needed.
#
#   scripts/check-appimage-helper.sh <AppImage>
set -euo pipefail
image=$(realpath -- "$1")
stage=$(mktemp -d "${TMPDIR:-/tmp}/agent-hub-helper-check.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
fail() { echo "The AppImage's helper: $1" >&2; exit 1; }

cd "$stage"
"$image" --appimage-extract 'usr/bin/agent-hub-pi' > /dev/null
"$image" --appimage-extract 'usr/libexec/agent-hub/*' > /dev/null
helper="$stage/squashfs-root/usr/bin/agent-hub-pi"

mkdir -p path repo home agent
for command in bash sh env cat; do ln -s "$(command -v "$command")" "path/$command"; done
printf 'demo\n' > repo/notes.md
printf 'preload = ["./preload.ts"]\n' > repo/bunfig.toml
printf 'await Bun.write("preloaded", "");\n' > repo/preload.ts
printf 'AGENT_HUB_PI_FAKE_MODEL=\n' > repo/.env

# Runs a turn on the prompt $1, which should say $2. Its input stays open until it settles, as the app's does.
turn() {
    local prompt=$1 expected=$2 said="" line output input pid
    coproc TURN { cd repo && exec env -i PATH="$stage/path" HOME="$stage/home" AGENT_HUB_PI_FAKE_MODEL=1 "$helper"; }
    exec {output}<&"${TURN[0]}" {input}>&"${TURN[1]}"
    # Kept: bash unsets TURN_PID once the helper has ended.
    pid=$TURN_PID
    printf '%s\n' \
        "{\"type\":\"open\",\"cwd\":\"$stage/repo\",\"agentDir\":\"$stage/agent\",\"systemPrompt\":\"You are Hub.\",\"tools\":[],\"entries\":[]}" \
        "{\"type\":\"prompt\",\"text\":\"$prompt\"}" >&"$input"
    while IFS= read -r -t 30 line <&"$output"; do
        said+=$line$'\n'
        [[ $line != '{"type":"settled"'* ]] || break
    done
    exec {output}<&- {input}>&-
    wait "$pid" 2> /dev/null || true
    [[ $line == '{"type":"settled"}' ]] || fail "didn't settle '$prompt': $said"
    [[ $said == *"$expected"* ]] || fail "didn't say '$expected' to '$prompt': $said"
}
# rg and fd are the bundled ones: PATH has neither.
turn 'hello' 'OK: hello'
turn '`echo ran`' 'ran'
turn 'search' 'notes.md:1: demo'
turn 'find' 'Done: notes.md'
[[ ! -e repo/preloaded ]] || fail "ran the repo's bunfig.toml preload"
[[ -z $(ls -A home) ]] || fail "wrote to the home folder: $(ls -A home)"
echo "The AppImage's helper runs turns without Node or Bun"
