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
program="$out/bin/agent-hub-acp"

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
    next="$out/bin/.agent-hub-acp.$$"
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
    --check) install_packages; run_bun licenses.ts --check; ./check.sh "$program" ;;
esac
