#!/bin/bash
# Puts the Claude Agent SDK that claude-agent-sdk.json pins into a new folder, as the app does on
# the user's machine (README.md). For checks and trials here: it's never part of a build.
#
#   adapters/fetch-sdk.sh <folder>
#
# The archive is kept in target/adapters/sdk, so only the first run needs the network. It's checked
# each time.
set -euo pipefail
folder=$1
here=$(cd "$(dirname "$0")" && pwd)
pinned() { sed -n "s/^  \"$1\": \"\(.*\)\",\{0,1\}\$/\1/p" "$here/claude-agent-sdk.json"; }
integrity() { echo "sha512-$(openssl dgst -sha512 -binary "$1" | openssl base64 -A)"; }

archive="$here/../target/adapters/sdk/$(pinned version).tgz"
if [[ ! -f $archive || $(integrity "$archive") != "$(pinned integrity)" ]]; then
    mkdir -p "$(dirname "$archive")"
    next="$archive.$$"
    trap 'rm -f -- "$next"' EXIT
    curl --fail --silent --show-error --location --retry 2 --max-time 120 --proto '=https' --proto-redir '=https' \
        --output "$next" "$(pinned url)" || { echo "Couldn't fetch $(pinned package) $(pinned version)" >&2; exit 1; }
    if [[ $(integrity "$next") != "$(pinned integrity)" ]]; then
        echo "$(pinned url) isn't the pinned one ($(integrity "$next"))" >&2
        exit 1
    fi
    mv -f "$next" "$archive"
fi
mkdir "$folder"
tar -xzf "$archive" -C "$folder" --strip-components=1
