#!/usr/bin/env bash
# Gives a new worktree the dependencies the main checkout has built, so its first build compiles
# only this repo's crates: a copy-on-write copy of them as the worktree's own target folder.
#
# It's Git's post-checkout hook, linked once per clone with `make worktree-hook`. `git worktree add`
# waits for its hook and fails with it, so this one works in the background and never fails.
# Where it can't help (a filesystem that can't share data, nothing built yet) it does nothing.
#
# Only packages Cargo.lock has from a registry are copied, never this repo's own. Cargo's lock is
# held meanwhile, so a build in the main checkout can't change what's being copied: one that
# runs already is waited for. The copy is made in the worktree's Git folder and renamed into
# place whole; if the worktree has a target by then, that one stays.

# Only as a worktree is made: Git then gives no commit it was at before.
[[ $1 =~ ^0+$ ]] || exit 0

seed() {
    local tree main git_dir from
    tree=$(git rev-parse --show-toplevel) || return
    git_dir=$(git rev-parse --absolute-git-dir) || return
    main=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)") || return
    from=$main/target/debug
    staged=$git_dir/target-seed
    # A clone's first checkout has no commit before it either.
    [[ $tree != "$main" && -f $tree/Cargo.lock && -d $from/build ]] || return
    # Renaming into place needs one filesystem.
    [[ $(stat -c %d "$tree" "$git_dir" "$from" | sort -u | wc -l) = 1 ]] || return

    # What every build holds alone (cargo's other locks are taken after it: waiting for this one
    # with one of those in hand could stall a build).
    exec 9<"$from/.cargo-build-lock" || return
    flock --shared --timeout 900 9 || return
    [[ ! -e $tree/target ]] || return

    trap 'rm -rf "$staged"' EXIT
    mkdir -p "$staged/debug/build" || return
    # One file first, as cp would go on through thousands where none can be shared.
    cp --reflink=always "$main/target/CACHEDIR.TAG" "$staged/" || return
    awk '/^name = /{ name = $3 } /^source = /{ gsub(/"/, "", name); print name }' "$tree/Cargo.lock" | sort -u |
        while read -r name; do
            [[ ! -d $from/build/$name ]] || printf '%s\0' "$from/build/$name"
        done |
        xargs -0 -r cp -a --reflink=always -t "$staged/debug/build" || return
    # Fails if a build has put anything in the worktree's target meanwhile.
    mv -T "$staged" "$tree/target"
}

seed </dev/null >/dev/null 2>&1 &
exit 0
