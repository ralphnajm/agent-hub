#!/bin/bash
# Builds the agent helper (helper/) into target/helper, laid out as it's
# installed: bin/agent-hub-pi, and rg and fd in libexec/agent-hub. Does
# nothing when it's newer than everything it's made from.
#
#   scripts/build-helper.sh            build
#   scripts/build-helper.sh --check    build, check the types and its notices, and run its tests
#   scripts/build-helper.sh --licenses build, and write its notices (make licenses)
set -euo pipefail
cd "$(dirname "$0")/.."
out="$PWD/target/helper"
helper="$out/bin/agent-hub-pi"
tools="$out/libexec/agent-hub"

status=0
bun=$(env -u BUN_OPTIONS scripts/helper-tools.sh "$tools") || status=$?
if ((status == 3)); then
    echo "Building without the Hub agent: its tools aren't pinned for this platform." >&2
    exit 0
fi
((status == 0)) || exit "$status"
# Neither the shell's Bun settings nor a user's bunfig.toml change the build.
run_bun() { env -u BUN_OPTIONS -u BUN_BE_BUN -u NODE_OPTIONS XDG_CONFIG_HOME="$out/none" "$bun" "$@"; }

if [[ ! -x "$helper" || -n $(find helper scripts/helper-tools.sh scripts/build-helper.sh \
    -path helper/node_modules -prune -o -path helper/tests -prune -o -path helper/licenses -prune -o \
    -name licenses.ts -o -name NOTICES.md -o -type f -newer "$helper" -print -quit) ]]; then
    # Install scripts of the packages stay off, as is Bun's default.
    (cd helper && run_bun install --frozen-lockfile --ignore-scripts --silent)
    mkdir -p "$out/bin"
    next="$out/bin/.agent-hub-pi.$$"
    trap 'rm -f -- "$next"' EXIT
    (cd helper && run_bun build.ts "$next")
    # Moved over the old one, which a running app may still use.
    mv -f "$next" "$helper"
fi

if [[ "${1:-}" = --licenses ]]; then
    cd helper
    run_bun licenses.ts
elif [[ "${1:-}" = --check ]]; then
    cd helper
    run_bun licenses.ts --check
    run_bun x tsc
    HELPER="$helper" run_bun test --timeout 30000 --concurrent --max-concurrency 4
fi
