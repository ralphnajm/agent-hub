# The adapters for Claude Code and Codex

`agent-hub-acp claude` and `agent-hub-acp codex` speak the [Agent Client Protocol](https://agentclientprotocol.com)
on stdin and stdout for the Claude Code or Codex installed on the machine. It's one program that needs neither Node
nor Bun, made of the two official adapters, unchanged.

- `CLAUDE_CODE_EXECUTABLE` or `CODEX_PATH` must name the installed program: none comes with the adapters.
- `build.sh` builds `target/adapters/bin/agent-hub-acp` with the Bun that `scripts/helper-tools.sh` pins (`make adapters`).
  `make check-adapters` also checks the notices and starts both. `make appimage` starts them again out of the AppImage.

## Anthropic's Claude Agent SDK

Claude's adapter needs the [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/overview), whose terms don't
clearly let us pass it on. So none of its code is in the program, the AppImage or this repository: the app downloads
it from npm for users who have Claude Code (`crates/ar-claude-sdk`, `src/claude_sdk.rs`). This is what it and `sdk.ts`
agree on:

- **What to fetch** is in [`claude-agent-sdk.json`](claude-agent-sdk.json), and nowhere else: `package`, `version`, `url`
  (npm's `.tgz`) and `integrity` (npm's: `sha512-` and the archive's SHA-512 in base64). The build reads it too, so the
  app has to be built from the same commit as its `agent-hub-acp`.
- **The folder** holds what's in the archive's `package/`, unchanged: `package.json` and `sdk.mjs` lie right in it. Use a
  folder for each version. Check `integrity` before unpacking, unpack beside the folder and rename it into place, so
  that it's there whole or not at all: the program looks only at the name and version in its `package.json`.
- **`AGENT_HUB_CLAUDE_SDK`** names that folder for `agent-hub-acp claude`, as an absolute path. `agent-hub-acp codex`
  doesn't look at it.
- **Exit code 78** means that the variable isn't set, or the SDK in the folder is missing, of another version or doesn't
  load: fetch it (again). It comes at once, before anything on stdout, with one error on stderr that says which. The
  adapters themselves don't end with 78.
- **Offline**, the program never downloads anything itself. With the folder in place it starts as usual, and without it
  Claude can't start until the app could fetch it. Codex isn't affected.

What keeps the SDK out: `overrides` in `package.json` installs the empty `no-sdk/` in its place, `build.ts` gives the
adapter `sdk.ts` instead and fails when the names in it aren't exactly those the adapter imports, and `build.sh` and
`check.sh` look for the SDK's own texts (`sdk-strings.txt`) in the program and in every file of the AppImage.

`check.sh` runs Claude's adapter with the real SDK, which `fetch-sdk.sh` puts into a temporary folder. The archive is
kept in `target/adapters/sdk`, so `make check` and `make appimage` need the network for it once, and fail offline
before that.

## Updating

1. Change the adapter's exact version in `package.json`, and run `bun install --omit optional` here with the pinned Bun.
2. If the build says that Claude's adapter wants another SDK, put it in `claude-agent-sdk.json`: `url` and `integrity`
   are `dist.tarball` and `dist.integrity` of `https://registry.npmjs.org/@anthropic-ai/claude-agent-sdk/<version>`.
   If it says that the names differ, change those in `sdk.ts`.
3. Run `make licenses` and `make check-adapters`, and commit `bun.lock` and the notices with it.

The oldest Claude Code or Codex an adapter runs is in its own `package.json` (`minimumClaudeCodeVersion`,
`minimumCodexVersion`). `MINIMUM_VERSION` in `crates/ar-claude` and `crates/ar-codex` is what the app asks for, and
`make check-adapters` fails when that's older.
