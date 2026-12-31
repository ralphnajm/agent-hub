#!/bin/bash
# Builds the adapters into target/adapters/bin/agent-hub-acp. Does nothing when
# it's newer than everything it's made from.
#
#   adapters/build.sh            build
#   adapters/build.sh --check    build, check its notices and start both adapters
#   adapters/build.sh --licenses build, and write its notices (make licenses)
set -euo pipefail
cd "$(dirname "$0")/.."
out="$PWD/target/adapters"
exe=""
[[ $(uname -s) != MINGW* ]] || exe=.exe
program="$out/bin/agent-hub-acp$exe"

status=0
bun=$(env -u BUN_OPTIONS scripts/helper-tools.sh) || status=$?
if ((status == 3)); then
    echo "Building without the adapters: Bun isn't pinned for this platform." >&2
    exit 0
fi
((status == 0)) || exit "$status"
# Neither the shell's Bun settings nor a user's bunfig.toml change the build.
run_bun() { env -u BUN_OPTIONS -u BUN_BE_BUN -u NODE_OPTIONS XDG_CONFIG_HOME="$out/none" "$bun" "$@"; }

cd adapters
# What the packages' optional ones hold is a `codex`: the installed one runs instead.
install_packages() { run_bun install --frozen-lockfile --ignore-scripts --omit optional --silent; }
if [[ ! -x "$program" || -n $(find package.json bun.lock claude-agent-sdk.json no-sdk main.ts sdk.ts sdk-strings.txt build.ts \
    build.sh ../scripts/helper-tools.sh -newer "$program" -print -quit) ]]; then
    install_packages
    mkdir -p "$out/bin"
    next="$out/bin/.agent-hub-acp.$$$exe"
    trap 'rm -f -- "$next"' EXIT
    run_bun build.ts "$next"
    if grep -qaF -f sdk-strings.txt "$next"; then
        echo "The adapters' program has code of Anthropic's Claude Agent SDK in it, which we don't pass on." >&2
        exit 1
    fi
    # Moved over the old one, which a running app may still use.
    mv -f "$next" "$program"
fi

case "${1:-}" in
    --licenses) install_packages; run_bun licenses.ts ;;
    --check)
        install_packages
        run_bun licenses.ts --check
        # The app mustn't start a program that the adapters refuse.
        for agent in claude:minimumClaudeCodeVersion:claude-agent-acp codex:minimumCodexVersion:codex-acp; do
            IFS=: read -r crate field package <<< "$agent"
            needs=$(sed -n "s/^ *\"$field\": \"\(.*\)\",\{0,1\}\$/\1/p" "node_modules/@agentclientprotocol/$package/package.json")
            has=$(sed -n 's/^pub const MINIMUM_VERSION.* = (\([0-9]*\), \([0-9]*\), \([0-9]*\));$/\1.\2.\3/p' "../crates/ar-$crate/src/lib.rs")
            if [[ -z $needs || -z $has || $(printf '%s\n' "$needs" "$has" | sort -V | head -n 1) != "$needs" ]]; then
                echo "crates/ar-$crate: MINIMUM_VERSION is '$has', and its adapter needs '$needs' or newer." >&2
                exit 1
            fi
        done
        ./check.sh "$program"
        ;;
esac
