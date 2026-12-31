<div align="center">

<img src="data/icons/hicolor/scalable/apps/io.github.ralphnajm.AgentHub.svg" width="96" alt="">

# Agent Hub

**One place to organize your work, and get it done.**

[![CI](https://github.com/ralphnajm/agent-hub/actions/workflows/ci.yml/badge.svg)](https://github.com/ralphnajm/agent-hub/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/ralphnajm/agent-hub?include_prereleases)](https://github.com/ralphnajm/agent-hub/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

</div>

Your tickets are in one tool, your pull requests in another, your documents in a third, and your AI chats in a few more.
Keeping them in step is work of its own.

Agent Hub is a desktop app that brings them together. Plan projects and tickets, keep them in sync with Linear and
GitHub, and hand any of the work to an agent, or to a bot that runs it for you. What needs you comes back to one inbox.

The aim is a single app for everything you use in a day. It isn't there yet, but this is what it does now.

![The board: tickets by status, with who is working on them](data/screenshots/board.png)

## What you can do with it

### Organize all your work

Projects with milestones, tickets with subtasks, labels, priorities and blockers, on a board or in lists you filter and
save. Triage holds what just came in. Documents and plans sit beside the tickets they belong to, and one search finds
all of it.

### Work across the tools you already use

Linear and GitHub are built in. Linear tickets and projects sync both ways, so your team sees them move. GitHub pull
requests that need you show up beside your own, and you comment on, approve and merge them there. Other tools connect
through MCP servers, which you set up once.

### Hand off any ticket

Assign a ticket to yourself, to an agent or to a bot: a feature to build, a bug to find, a question to research, a
document to write. Agents work side by side, each on code in its own Git worktree, so none gets in another's way.

### Put a bot in charge

Give a **bot** a purpose, such as looking after a repo or leading a project. It splits goals into tickets, hands them
out, answers questions, checks the results and brings you the decisions. It keeps its own memory and instructions, so
next week it still knows what you decided and why.

![A bot's chat: it split a request into tickets, two are being built, and one pull request waits](data/screenshots/bot.png)

### Automate what repeats

Automations start work on their own:

- **On a schedule:** every 30 minutes, weekdays at 9:00, or once next Tuesday.
- **When something happens:** a ticket changes status, a pull request is opened or merged, a document gets a new version,
  files change in a repo.

An automation can message a bot, make a ticket or run a script the bot wrote. Scripts take care of routine checks
without using your AI plan, and call the bot only when something needs thought.

### One inbox for what needs you

Agent Hub opens on one list of what's new: questions, plans to approve, reviews, finished work and agents that stopped.
Pick an entry and the ticket, plan, pull request or chat opens beside it: answer or approve it there, and go on to the
next.

### Stay the one who decides

Move a ticket to Planning to get a written plan first, and approve it or send it back with a note. Finished code arrives
as a pull request with its diff, commits and comment threads. Request changes and they get made; approve and it merges.
Give a repo required checks, and nothing merges until they pass, unless you say so.

![A pull request: the changed files, side by side](data/screenshots/review.png)

### See where every branch stands

Open a repo on its commit graph: how its branches relate, which are ahead of their upstream or behind it, and what was
committed last, with its tags, worktrees and stashes a click away. Search all of it by message, author, id or path.

### Use the AI plans you already pay for

Agent Hub works with your Claude and ChatGPT plans, with your own sign-ins. Pick a model for each chat, ticket and bot,
or run chats and tickets on the Claude Code and Codex you have installed, set up the way you like them, and see what's left of each plan. When one hits its usage limit, its work waits for the reset, or you continue it on the
other.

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

### Windows

There's an early build for 64-bit Windows, and no release of it yet. Take `agent-hub-windows` from the latest
[Windows run](https://github.com/ralphnajm/agent-hub/actions/workflows/windows.yml) on GitHub (this needs a GitHub
account), extract the whole zip and open **Agent Hub**. It needs [Git](https://git-scm.com/download/win).

- **What works:** the app starts, and its tests for tickets, documents, pull requests and repos pass there.
- **What's untried:** chats and tickets on Claude Code or Codex. They're built in, but nobody has run them on a Windows
  computer yet.
- **What's missing:** Hub, so bots don't run and you can't sign in to ChatGPT from Agent Hub. Voice input. Updates: get a
  new zip instead. The build isn't signed, so Windows may warn you before it opens.
- **After a crash,** agents that were running aren't found and stopped. Look for them in Task Manager.

> Agent Hub is in alpha: it's used every day, and it changes every day. Linux is where it's used. macOS is a target too,
> but has no download.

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
