#!/bin/bash
# The pinned tools the agent helper is built from and ships with: Bun builds
# it, and ripgrep and fd go beside it (pi would download them). Downloads each
# once into target/helper-tools, checked by SHA-256, and prints Bun's path.
#
#   scripts/helper-tools.sh [libexec folder]    also puts rg and fd there
set -euo pipefail
cd "$(dirname "$0")/.."
cache="$PWD/target/helper-tools"
mkdir -p "$cache"

BUN=1.5.0 RG=16.0.0 FD=10.5.2
bun_url=https://github.com/oven-sh/bun/releases/download/bun-v$BUN
rg_url=https://github.com/BurntSushi/ripgrep/releases/download/$RG
fd_url=https://github.com/sharkdp/fd/releases/download/v$FD

# The x86-64 builds of Bun are the ones that run without AVX2. The Linux builds of rg and fd are
# static, so they run on any distribution.
case "$(uname -sm)" in
    'Linux x86_64')
        bun=bun-linux-x64-baseline bun_sha=95e57eecbe15d4570b0353bad0e9eee33656c8a4e533aee867781adbe2da701d
        rg=ripgrep-$RG-x86_64-unknown-linux-musl rg_sha=54268ab4643c00a290a29b0086066d64b3f56236dd805ec64629a86f9bd29fd0
        fd=fd-v$FD-x86_64-unknown-linux-musl fd_sha=7e2d07fa2b8807642aaec67b7e2972a9fbe4db26fcb340a7372392db42b26694 ;;
    'Linux aarch64')
        bun=bun-linux-aarch64 bun_sha=24f0230bcb70747cf48920197a22ba4e057d67636381a3a764b6a77f7062f159
        rg=ripgrep-$RG-aarch64-unknown-linux-musl rg_sha=374f1886be881e8e8683d7107278f7af1b6017fda75eb97de71f5783f42b0110
        fd=fd-v$FD-aarch64-unknown-linux-musl fd_sha=63ea52cb31586e6d98efa2f06d73d542f16c7d0c4af0f07b579aaf9714cf907a ;;
    'Darwin x86_64')
        bun=bun-darwin-x64-baseline bun_sha=4a680c67c2534ead464546ef32f541a74de6559790ff9876e029e937d0dfc4ec
        rg=ripgrep-$RG-x86_64-apple-darwin rg_sha=aa9183b0e0bfac03c5818895ad18b75001c402d230063898abfe5a58cd413caa
        fd=fd-v$FD-x86_64-apple-darwin fd_sha=0f02e6000a8c896cd254cf4dccc7da1e604e77a32c6783609eed5e4cb07785e3 ;;
    'Darwin arm64')
        bun=bun-darwin-aarch64 bun_sha=f194c2c97c18cf3b1e55b5be86bcc6f31d8fb614e196da266986df44027e6e67
        rg=ripgrep-$RG-aarch64-apple-darwin rg_sha=5a145656d5067144001bfce6648767fd3254599aa736f1ffdb7fb907760b8ca1
        fd=fd-v$FD-aarch64-apple-darwin fd_sha=81bf98a16d3d7230e4a9123fcede243d71ea31a577113476ed43f1cdf4773162 ;;
    # Only Bun: the helper isn't built for Windows.
    MINGW64_NT*' x86_64')
        bun=bun-windows-x64-baseline bun_sha=b6f2774ac46a886adfc51882b1246fb2bc7ea54eda23de045877c09c65990238
        [[ -z "${1:-}" ]] || { echo "No pinned ripgrep and fd for Windows" >&2; exit 3; } ;;
    *)
        echo "No pinned Bun, ripgrep and fd for $(uname -sm)" >&2
        exit 3 ;;
esac

sha256() { if command -v sha256sum > /dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }

# Runs side by side (two makes) each work in their own folder and move the result in place.
stage=$(mktemp -d "$cache/.stage.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT

# A folder without its program isn't a download: CI's Rust cache empties the folders in target but keeps them.
fetch() {
    local name=$1 archive=$2 sha=$3 url=$4 program=$5
    [[ -x "$cache/$name/$program" ]] && return
    curl --fail --silent --show-error --location --retry 2 --proto '=https' --proto-redir '=https' \
        --output "$stage/$archive" "$url/$archive"
    if [[ $(sha256 "$stage/$archive") != "$sha" ]]; then
        echo "$archive isn't the pinned one (SHA-256 $(sha256 "$stage/$archive"))" >&2
        exit 1
    fi
    case "$archive" in
        # Windows' own tar takes zips, and Git Bash has no unzip.
        bun-windows-*.zip) "$SYSTEMROOT/System32/tar.exe" -xf "$(cygpath -w "$stage/$archive")" -C "$(cygpath -w "$stage")" ;;
        *.zip) unzip -q "$stage/$archive" -d "$stage" ;;
        *) tar -xzf "$stage/$archive" -C "$stage" ;;
    esac
    [[ -x "$cache/$name/$program" ]] && return
    rm -rf -- "${cache:?}/$name"
    mv "$stage/$name" "$cache/$name" 2> /dev/null || [[ -x "$cache/$name/$program" ]]
}

fetch "$bun" "$bun.zip" "$bun_sha" "$bun_url" bun
if [[ -n "${1:-}" ]]; then
    fetch "$rg" "$rg.tar.gz" "$rg_sha" "$rg_url" rg
    fetch "$fd" "$fd.tar.gz" "$fd_sha" "$fd_url" fd
    mkdir -p "$1"
    install -m755 "$cache/$rg/rg" "$cache/$fd/fd" "$1/"
fi
echo "$cache/$bun/bun"
