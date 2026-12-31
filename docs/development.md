# Development

How to build, check and release Agent Hub, and how to make a theme for it. For how it works inside, see
[Architecture](architecture.md); for UI conventions, [DESIGN.md](../DESIGN.md).

## Building

Install [rustup](https://rustup.rs) and update the stable toolchain. The workspace requires
Rust 1.100 or newer. Install Git, Make, a C compiler and the native development packages
for your distribution.

```sh
# Fedora
sudo dnf install git make gcc rustup libxkbcommon-devel libxkbcommon-x11-devel wayland-devel vulkan-loader-devel fontconfig-devel freetype-devel libxcb-devel libX11-devel desktop-file-utils appstream
# Ubuntu
sudo apt install git make build-essential libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev libxcb1-dev libx11-xcb-dev desktop-file-utils appstream
```

Then build and check from the checkout, directly on the host. rustup installs the toolchain
and components `rust-toolchain.toml` asks for on first use. The first build also downloads the pinned
tools of the Hub agent's helper into `target/helper-tools` (this needs `curl` and `unzip`).

`ffmpeg` (with `ffprobe`) is optional: the app uses it for a video's still and length. The steps files that
check videos (`scripts/steps/*media*.txt`) need it to make their clips.

```sh
make build
make check
```

| Command | What it does |
| --- | --- |
| `make build` | Compile the debug binary and the Hub agent's helper |
| `make worktree-hook` | Have new worktrees start with the dependencies built in the main checkout (once per clone) |
| `make helper`, `make check-helper` | Build the helper into `target/helper`, or also check its types and notices and run its tests |
| `make adapters`, `make check-adapters` | Build the program that runs Claude Code and Codex into `target/adapters` (the app's tests and `make check-ui` need it), or also check it |
| `make`, `make all`, `make release` | Compile the locked, optimised release build (thin LTO and stripped) |
| `make run ARGS=path/to/repo` | Open the debug app on your desktop |
| `make dev ARGS=path/to/repo` | Rebuild and restart on saved changes with `watchexec` |
| `make hot ARGS=path/to/repo` | Hot-patch changes with the Dioxus CLI (`dx`) |
| `make screenshot NAME=thread ARGS=path/to/repo` | Capture the built app on a private headless display |
| `make check` | Check third-party notices, formatting, lint, the helper, tests, desktop files and release metadata |
| `make check-ui` | Run the headless UI flows in parallel against a stand-in agent |
| `make licenses` | Regenerate the bundled third-party notices |
| `make fmt`, `make fmt-check` | Format Rust code or verify its formatting |
| `make lint`, `make test` | Run workspace Clippy with warnings as errors or run workspace tests |
| `make validate`, `make check-version` | Validate desktop and AppStream files or verify the changelog and AppStream version entries |
| `make install`, `make uninstall` | Install or remove the app under `PREFIX` (default `/usr/local`) |
| `make deb`, `make rpm` | Build Linux packages |
| `make appimage` | Build the x86-64 AppImage on the host |
| `make install-appimage`, `make uninstall-appimage` | Install or remove the AppImage for the current user |
| `make clean` | Remove Cargo build output |

`make run`, `make dev` and `make hot` open the app on the desktop and refuse
to run in agent shells. For a screenshot, build first and run the screenshot
target.

```sh
make build
make screenshot NAME=thread ARGS=path/to/repo
```

To capture the AppImage on the host's private display, use
the screenshot target with the built image.

```sh
make screenshot NAME=appimage BIN="target/AgentHub-$(scripts/version.sh)-x86_64.AppImage"
```

The script uses headless Mutter with Xwayland, a private D-Bus session, `xprop` and
ImageMagick's `import`. It saves `target/headless/thread.png` and
`target/headless/thread.log`, keeps app data under `target/headless/xdg`, and
stops the app and display when it finishes. See [the script](../scripts/screenshot.sh)
for options including `WAIT`, `SIZE` and `HEADLESS_XDG`.

### Dependencies in new worktrees

Every worktree has its own `target`, so its first build would compile every dependency again. Run `make worktree-hook`
once in a clone to avoid that: it links `scripts/seed-target.sh` as Git's `post-checkout` hook, and each worktree made
after it gets a copy of the main checkout's built debug dependencies, never of this repo's own crates.

- The copy shares its data with the original (`cp --reflink=always`), so it takes about a second and hardly any disk. It
  needs Linux and a filesystem that can do that, such as Btrfs or XFS; elsewhere the worktree starts empty, as without
  the hook.
- It's made in the background and appears whole. While a build runs in the main checkout it waits for it, up to 15
  minutes. If the worktree's own build starts first, that one goes on and the copy is dropped.
- `make worktree-hook` fails if the clone has a `post-checkout` hook already: call the script from yours, with its
  arguments. Remove `.git/hooks/post-checkout` to stop it.

## Windows

`.github/workflows/windows.yml` runs the workspace's tests on GitHub's Windows machine, and makes a zip of the app, on
every push to `main` and by hand (**Run workflow**). It's apart from the other checks: it took 14 minutes with a cache
and 20 without, and no release waits for it.

- `scripts/build-windows-zip.sh` makes `target/AgentHub-<version>-windows-x86_64.zip`, in Git Bash on 64-bit Windows with
  Rust's MSVC toolchain. It checks that the zip holds what it should and none of Anthropic's Claude Agent SDK, and starts
  Claude Code's adapter. The Hub agent's helper isn't built for Windows.
- `scripts/check-windows-start.ps1` opens the app out of the zip, checks that it stays up, that a second start goes to the
  first and that it closes, and keeps a screenshot and its log (the run's `windows-start`).
- `Agent Hub.exe` ([`ar-windows-launcher`](../crates/ar-windows-launcher)) starts `bin\agent-hub.exe`, a console program,
  without a console window. Start `bin\agent-hub.exe` in a terminal to see what it prints.
- Take a path's full form with `ar_repo::canonical`, never `Path::canonicalize`, where git or the user gets it, and link a
  file in a text with `ar_tasks::files::linked`.
- Tests that run shell scripts as stand-ins are `cfg(unix)`. One that can't pass on Windows for another reason is ignored
  there and says why.

From Linux, `make check-cross` checks the code for Windows without making a program.

## The Hub agent's helper

[`helper/`](../helper) is the program behind Agent Hub's own agent (see
[Architecture](architecture.md#agent-hubs-own-agent)): TypeScript on pi's SDK, built by `scripts/build-helper.sh` into
one executable that needs neither Node nor Bun. `scripts/helper-tools.sh` pins Bun, ripgrep and fd by SHA-256 for Linux
and macOS; on other platforms the app builds without the helper, and only that agent is missing. The app finds it at
`target/helper/bin/agent-hub-pi` when it runs from `target/debug` or `target/release`.

- Versions are exact in `helper/package.json` and `helper/bun.lock`. pi-claude-code is pinned to a commit of its GitHub
  repository. **The npm package named `pi-claude-code` is someone else's: never install it by that name.**
- With `AGENT_HUB_PI_FAKE_MODEL=1` in its environment it has a model that answers without a network
  ([`fake.ts`](../helper/src/fake.ts) says what each word in a message does). The tests and `scripts/steps/hub-*.txt`
  use it.
- After a pi update, record the adapter's fixtures again (`crates/ar-pi/tests/fixtures/README.md`).
- `make appimage` ends by running turns of the packaged helper with nothing else on `PATH`
  (`scripts/check-appimage-helper.sh`).

## Headless UI checks

`make check-ui` clicks through the built app headless, running each steps file
under `scripts/steps/` against a fresh demo repo and a stand-in for Agent Hub's own
agent ([`fake-hub.py`](../scripts/fake-hub.py)), signed in to ChatGPT and Claude, where a
word in the message picks what it does. Build first with `make build`. While working
on a flow, run the steps files for that area and any others that go through what you
changed. Whoever merges runs the full suite, once.

A steps file about Claude Code or Codex themselves, or about the real helper, says so in
a setup line ([`ui-agents.py`](../scripts/ui-agents.py)):

```sh
# setup: "$ROOT/scripts/ui-agents.py" claude codex
```

With `claude` or `codex` first, that line also has new chats, bots and tickets start on that agent (`AR_TEST_AGENT`);
with `hub` first they start on Hub, as in the app. Claude Code is always installed in the fixture, Codex only when the
line names it, and the ones of your machine are never found (`AR_TEST_AGENT_PATH`).

```sh
make check-ui STEPS="scripts/steps/tasks-*.txt"
make check-ui
make check-ui JOBS=1
```

By default, the runner uses half the available CPUs, rounded down, with one to six
workers. Set `JOBS` to choose another limit. Across every checkout, at most a
quarter of the CPUs' worth of files run at once (`SLOTS`), in the user's systemd
background slice, so the apps in use go first. Each steps file gets a fresh repo
and its own Xvfb display, D-Bus session, and XDG directories. Setup lines
(`# setup: command`), `sh` steps and the app share the fixture's `HOME` and Git
config, seeded with the demo identity and `main` as the default branch. Results
print in completion order. Screenshots, logs and fixtures are under
`target/headless/ui/<name>/`. On a failed screenshot run, `<name>-xvfb.log`
and `<name>-xvfb.status` keep the X server's output and shell exit status, even
if the display is gone and no failure screenshot can be taken. The status file
also identifies the process and records any signals sent during cleanup.

Steps start as soon as the app window has painted. Use `text` and `notext` for
accessible labels, `sql`, `entity` and `item` for persisted data, and `log` for
app output. The default timeout is five seconds. Prefix a condition with
`within SECONDS` for a longer wait. Text checks use Linux AT-SPI and Python's
`pyatspi` module. A plain `wait MS` is only for the moments nothing can be
observed, such as before checking that something doesn't happen. See
[the step reference](../scripts/interact.py).

[CI](../.github/workflows/ci.yml) runs `make check` on Ubuntu 24.04 and builds
the AppImage on pushes to `main` and on pull requests. A new version pushed to `main`
publishes a GitHub release with the AppImage attached.

## README screenshots

The README's screenshots show a made-up project. To take them again, build and run:

```sh
SIZE=1440x900 scripts/check-ui.sh scripts/demo/readme.txt
```

They land in `target/headless/ui/readme/`; copy the ones the README uses to `data/screenshots/`. Never use
screenshots of real work.

## Installing your own build

`make appimage` builds on the host and writes `target/AgentHub-<version>-x86_64.AppImage`. The build bundles the
app libraries missing from the host and uses the host's glibc and graphics stack. It caches the pinned AppImage
packager and runtime under `target/`. `make install-appimage` installs that build and its launcher, and
`make uninstall-appimage` removes the launcher, icons and both AppImage versions.

To install without an AppImage:

```sh
make install PREFIX=~/.local    # just for you; "Agent Hub" then shows up in app search
sudo make install               # system-wide, into /usr/local
```

## Themes

Agent Hub opens in its own dark theme; Settings › Appearance switches to its light theme or
follows the system. Every color, font size and corner radius comes from the theme, so a theme
file restyles the whole app. Put theme files in `~/.config/agent-hub/themes/`, in
[gpui-component's theme format](https://github.com/longbridge/gpui-component/tree/main/themes)
(the built-in ones are in [`themes/agent-hub.json`](../themes/agent-hub.json)), and pick one by
name in Settings › Appearance › Theme file; it's used while the app is in that theme's mode. Changes to the files show right away.

## Third-party notices

Run `make install-cargo-about` to install the pinned notice generator. Run `make licenses` whenever `Cargo.lock`,
`about.toml`, or the bundled-asset notices in `about.hbs` change, and when the helper's packages or tools do: their part is
`helper/NOTICES.md`, written by `helper/licenses.ts`. `make check-licenses` skips what it already checked: it remembers its last
good inputs in the repo's Git folder.

## Coming from Agent Review

Agent Hub was called Agent Review before 2.0. The command and package are now `agent-hub`, and the desktop app ID
`io.github.ralphnajm.AgentHub`. On startup, Agent Hub moves each old XDG config, data, state or cache folder from
`agent-review` to `agent-hub` if the new folder is absent. `AGENT_REVIEW_LOG` and `AGENT_REVIEW_TRACE` are
fallbacks for `AGENT_HUB_LOG` and `AGENT_HUB_TRACE`.

## Releasing

Describe every user-facing change in `CHANGELOG.md` under `## [Unreleased]` as you make it.
To release:

1. Bump `version` in `Cargo.toml` following [Semantic Versioning](https://semver.org/): patch
   for fixes, minor for new features, major for breaking changes. Run `cargo build` so
   `Cargo.lock` picks up the new version, then run `make licenses`.
2. Rename `## [Unreleased]` in `CHANGELOG.md` to `## [x.y.z] - YYYY-MM-DD`.
3. Add a matching `<release version="x.y.z" date="YYYY-MM-DD"/>` entry at the top of
   `<releases>` in `data/io.github.ralphnajm.AgentHub.metainfo.xml`.
4. Run `make check` (it fails if the changelog or metadata entry is missing), commit and push.

When the build succeeds, CI creates the `vx.y.z` tag and a GitHub release with the AppImage
attached and the changelog section as its notes. A push without a version bump runs the
checks and builds the AppImage without publishing another release.
