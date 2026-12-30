<div align="center">

<img src="data/icons/hicolor/scalable/apps/io.github.ralphnajm.AgentHub.svg" width="96" alt="">

# Agent Hub

**Run a team of coding agents. Stay the one who decides.**

[![CI](https://github.com/ralphnajm/agent-hub/actions/workflows/ci.yml/badge.svg)](https://github.com/ralphnajm/agent-hub/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/ralphnajm/agent-hub?include_prereleases)](https://github.com/ralphnajm/agent-hub/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

</div>

One coding agent in a terminal is useful. Five of them, in five terminals, are a second job: who's working on what,
who's stuck, what changed, what's ready to merge.

Agent Hub is a desktop app that takes over that job. Say what you want. Bots split it into tickets, put Claude Code
and Codex to work on them, check the results and come back with what needs you: a question, or a pull request.

![A bot's chat: it split a request into tickets, two agents are building, and one pull request waits](data/screenshots/bot.png)

## What you can do with it

### Hand over a goal, not a prompt

Give a **bot** a purpose, such as looking after a repo or leading a project. It plans the work, hands tickets to
agents, answers their questions, and reads what they built before you do. You talk to the bot; the bot talks to its
team. It keeps its own memory and instructions, so next week it still knows what you decided and why.

### Get more done at once

Every ticket gets its own agent in its own Git worktree, so several can work on the same repo without getting in each
other's way. The board shows who's on what, what's blocked, and what waits on you.

![The board: tickets by status, with the agents working on them](data/screenshots/board.png)

### One inbox for what needs you

Questions, plans to approve, reviews and finished work arrive in one list. Pick an entry and the ticket, plan or pull
request opens beside it: answer or approve it there, and go on to the next.

### Agree on the plan before the code

Move a ticket to Planning and a planner reads your code and writes down how the work should go. Approve it, or send it
back with a note. Building starts from a plan you agreed to.

### Review agents the way you review people

Finished work arrives as a pull request: the diff, the commits, and threads you can comment in. Request
changes and the agent answers and fixes. Approve and it merges. Give a repo required checks, and nothing merges until
they pass.

![A pull request: the changed files, side by side](data/screenshots/review.png)

### See where every branch stands

Open a repo on its commit graph: how its branches relate, which are ahead of their upstream or behind it, and what was
committed last, with its tags, worktrees and stashes a click away. Search all of it by message, author, id or path.

### Keep Linear and GitHub, skip the tab switching

Linear tickets and projects sync both ways, so an agent can work on a Linear ticket and your team sees it move. GitHub
pull requests that need you show up beside your agents' own, and you can comment on, approve and merge them there.

### Let it run without you

Bots work on a schedule or when something happens: an agent finishes, or a pull request starts waiting on you. They can write
small scripts for routine checks, which cost no tokens and wake the bot only when something needs thought. You get a
notification when it's your turn.

### Use the plans you already pay for

Agent Hub runs Claude's and ChatGPT's models on the plans you have, with your own sign-ins. Pick a model for each chat,
ticket and bot, and see what's left of each plan. When one hits its usage limit, its work waits for the reset, or you
continue it on the other. Set up your MCP servers once, and every agent has them.

## Get started

You need a Claude or a ChatGPT plan. Claude's models run through [Claude Code](https://claude.com/claude-code), installed
on your machine. On x86-64 Linux:

```sh
repo=https://api.github.com/repositories/1415350920; curl -fsSL -H 'Accept: application/vnd.github.raw+json' "$repo/contents/scripts/install.sh" | bash -s -- --prerelease "$repo"
```

This installs the current pre-release as `~/Applications/AgentHub.AppImage` and adds **Agent Hub** to your app launcher,
without sudo. You can also download the AppImage from the [releases page](https://github.com/ralphnajm/agent-hub/releases).
From then on, Agent Hub tells you about new versions and updates itself when you say so.

Then:

1. Open Agent Hub, sign in to Claude, ChatGPT or both, and pick your repos. It suggests those you've used with Claude
   Code and Codex.
2. Start a chat, or press **+** beside **Bots** and tell your first bot what it's for.
3. Ask for something you've been putting off.

> Agent Hub is in alpha: it's used every day, and it changes every day. macOS and Windows are targets too, but only
> Linux has downloads for now.

## Under the hood

- **Native and fast.** Written in Rust on [GPUI](https://www.gpui.rs), the GPU-accelerated UI framework of the Zed
  editor. No Electron.
- **Local first.** Tickets, chats and pull requests live in a database on your machine. The app works offline, and syncs with
  Linear and GitHub in the background. Secrets stay in your system's keyring.
- **Your agents, unmodified.** It drives the real command-line tools through their own structured protocols, and never
  edits their configuration.
- **Open to agents.** What you can do with tickets, pull requests and documents, agents can do too, through tools the app gives
  them.

To learn more, read the [architecture](docs/architecture.md), or [build it yourself](docs/development.md).

## Contributing

Bug reports, ideas and pull requests are welcome. Please run `make check` before opening a pull request, and add a line
to `CHANGELOG.md` if users will notice the change. [Development](docs/development.md) has the rest.

## Who built this?

Agent Hub is written by [Claude](https://claude.com/claude-code), much of it from inside Agent Hub, and designed,
reviewed and managed by humans.

## License

[MIT](LICENSE). See [Third-party notices](THIRD-PARTY-NOTICES.md) for bundled assets and Rust dependencies.
