#!/bin/bash
# Builds the app for Windows as a zip that needs nothing installed, checks what's in it and prints
# its path. Runs on Windows, in Git Bash with Rust's MSVC toolchain, as CI does.
#
#   scripts/build-windows-zip.sh
#
# Agent Hub.exe starts bin/agent-hub.exe, which finds the adapters beside it. The Hub agent's helper
# isn't built for Windows.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(uname -sm) = MINGW64_NT*' x86_64' ]] || { echo "Run this on 64-bit Windows, in Git Bash." >&2; exit 1; }

name="AgentHub-$(scripts/version.sh)-windows-x86_64"
mkdir -p target
stage=$(mktemp -d "$PWD/target/.windows-zip.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT

adapters/build.sh
# With the C runtime inside, so that no Visual C++ package has to be installed.
export RUSTFLAGS="-C target-feature=+crt-static"
target=x86_64-pc-windows-msvc
cargo build --release --locked --target "$target" -p agent-hub -p ar-windows-launcher

folder="$stage/$name"
mkdir -p "$folder/bin"
cp "target/$target/release/ar-windows-launcher.exe" "$folder/Agent Hub.exe"
cp "target/$target/release/agent-hub.exe" target/adapters/bin/agent-hub-acp.exe "$folder/bin/"
cp LICENSE "$folder/LICENSE.txt"
cp THIRD-PARTY-NOTICES.md "$folder/"
# Windows' own tar, which writes zips; Git's doesn't.
(cd "$stage" && "$SYSTEMROOT/System32/tar.exe" -a -cf "$name.zip" "$name")

# From here on, only what comes out of the zip.
mkdir "$stage/out"
(cd "$stage" && "$SYSTEMROOT/System32/tar.exe" -xf "$name.zip" -C out)
expected="Agent Hub.exe
LICENSE.txt
THIRD-PARTY-NOTICES.md
bin/agent-hub-acp.exe
bin/agent-hub.exe"
found=$(cd "$stage/out/$name" && find . -type f | sed 's|^\./||' | LC_ALL=C sort)
[[ $found = "$expected" ]] || { printf 'The zip should hold:\n%s\nIt holds:\n%s\n' "$expected" "$found" >&2; exit 1; }

# None of Anthropic's Claude Agent SDK may be in it. The texts looked for have to be in the SDK.
adapters/fetch-sdk.sh "$stage/sdk"
while IFS= read -r string; do
    grep -qaF -- "$string" "$stage/sdk/sdk.mjs" || { echo "sdk-strings.txt: the SDK no longer has '$string'" >&2; exit 1; }
done < adapters/sdk-strings.txt
if with_sdk=$(grep -rlaF -f adapters/sdk-strings.txt -- "$stage/out"); then
    echo "Code of Anthropic's Claude Agent SDK, which we don't pass on, is in: $with_sdk" >&2
    exit 1
fi

# Claude Code's adapter starts with the SDK as the app gives it, and says when it has none.
# It only asks Claude Code whether it's signed in.
acp="$stage/out/$name/bin/agent-hub-acp.exe"
ask='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":2,"capabilities":{},"info":{"name":"agent-hub","version":"0"}}}'
export CLAUDE_CODE_EXECUTABLE='C:\Windows\System32\where.exe'
answer=$( (echo "$ask"; sleep 15) | AGENT_HUB_CLAUDE_SDK=$(cygpath -w "$stage/sdk") "$acp" claude | head -n 1)
[[ $answer = *'"id":1,"result":'*'"protocolVersion":2,'* ]] || { echo "Claude Code's adapter answered: $answer" >&2; exit 1; }
status=0
"$acp" claude < /dev/null || status=$?
((status == 78)) || { echo "Claude Code's adapter ended with $status instead of 78 without the SDK" >&2; exit 1; }

mv -f "$stage/$name.zip" target/
echo "target/$name.zip"
