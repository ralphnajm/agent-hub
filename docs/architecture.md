# Agent Hub architecture

Agent Hub is a Cargo workspace with a native GPUI app and nine GPUI-free libraries.
The app runs the user's installed agent CLIs, Claude Code and Codex, and [an agent of its own](#agent-hubs-own-agent).

## Local first

The app is stateful and local first (the owner's standing principle, 2026-12-01):

- **The local store is the source of truth.** The UI reads only local data and never waits on the
  network or on an agent CLI to show something it has seen before.
- **App state persists and restores fully**: open repos, the conversation open, the rail and
  its panels with their sizes, selected files, scroll positions, unsent drafts, filters and the
  window. Quitting and reopening comes back to the same place in every section, with one exception: the app
  opens on [the inbox](#the-inbox), with the entry last open, wherever it was left. It's where the user starts.
  (Debug builds start in the section they were left in with `AR_TEST_START=last`, as the UI checks do.)
- **Integrations sync in the background** (GitHub, Linear, Sentry and later others): one sync
  engine with a connector per service, pulling incrementally (cursors, ETags, updated-since),
  aware of rate limits and backing off on errors; webhooks or events later. The design for Linear
  and GitHub (an item's host, providers as connectors, the mapping, and the tickets to build it)
  is in [Integrations: hosts and providers](integrations.md); none of it is built yet.
- **Writes go local first**, then out through an outbox: queued, retried and idempotent. Remote
  wins for remote-owned fields, and the user is shown when that overrides a local change.
- **It works fully offline.** Each integration shows a small sync status: synced, syncing,
  offline, error or needs sign-in.
- Profiles and avatars follow the same pattern.

The data layer ([`ar-data`](../crates/ar-data)) is where this lands. The UI and the app's tools write only through
actions, which validate, apply in one transaction, log their changes and queue effects; views subscribe to the
changes and re-read. A sync engine runs one connector per external service (the agent CLIs, git and GitHub, later
Linear, Sentry and multiplayer): each pulls into the data layer in the background and carries out queued effects.
Today's JSON and JSONL files move in one domain at a time (usage first), each imported once after a backup and kept
read-only for a release.

The app opens `hub.db` first thing at start (`data::open`, before anything reads a setting),
importing what older builds kept in files. If it can't be opened, such as a file a newer build
migrated past this one's schema (`Error::Newer`), the app shows why on a screen of its own with
Quit (`ui::run_data_error`) and leaves the file alone: it never starts over with empty data,
which would look like a first run.

Version 13 changes nothing but the version: from it on, rows can name [Agent Hub's own agent](#agent-hubs-own-agent)
(`hub`), which an earlier release can't read. The file is backed up before it, as before any step.

### How the app is used

The app counts how it's used ([`ar_data::app_usage`](../crates/ar-data/src/app_usage.rs)), so a feature nobody uses
can be told from one nobody finds. **It stays in `hub.db` on this computer: the app sends it nowhere**, and no
connector reads it. The one way out is the `app_usage` tool, which gives the user's own bots the totals; what a bot
reads goes to the model it runs on, as with any tool's answer.

| Counted | By |
| --- | --- |
| Screens, tabs and panels opened | place, such as `tickets.board` or `chat.files` |
| Commands run | command, and `shortcut`, `button` or `menu` |
| The global search | the tab it closed on, and whether a result was opened |
| The wait from sending a message to the agent's first words (or question) | a chat or a bot's thread, in groups from `up_to_2s` to `over_5m`, with the time in all |

- **Only names from the fixed lists in that file, counts and durations.** `Count` can't hold anything else: no text,
  title, path, query or id.
- **Daily totals**: the `app_usage` table has a row per day (the user's local one), thing and way. Counts add up in
  memory ([`src/app_usage.rs`](../src/app_usage.rs)) and are written together every minute, at quit and before the
  tool answers; a crash loses the last minute. They're written beside the actions, not as one: a count changes nothing
  of the user's, and would fill the action log and wake its subscribers.
- **Kept 90 days**, today included: `Hub::prune` drops older ones with the action log's.

It's counted where everything passes, not in each button. The workspace compares what it shows each time it draws
(`WorkspaceView::count_places`): what came on screen since counts, however it was reached, but not what the app starts
on, another item on the same screen, or a panel that comes back with its screen. `WorkspaceView::run`
([`src/ui/commands.rs`](../src/ui/commands.rs)) is the command dispatch: a new command with a shortcut goes in `Command`
and runs through it, from its keys, buttons and menus alike. A few act on something of their own (stopping the agent,
voice input, a ticket's fields, Fetch in Repos, which has no shortcut, and the search of a repo's commits) and are counted there. The search counts as it closes. The thread runner times the
answer: a message that waits for a running turn isn't answered by that turn's words, and a turn that is stopped, fails,
says nothing or hits a usage limit isn't timed.

### Data migrations

The schema (tables and indexes) changes through `ar_data::migrate::STEPS`, one version at a
time as the file opens. Data kept in an older shape changes through data migrations: small
scripts in [`src/migrations/`](../src/migrations), one file each, named for the day it was added
and what it converts (`2026_12_08_reviews_as_branch_pairs.rs`), with a doc comment saying what
and why, listed in order in `migrations::SCRIPTS`. Every script runs at every start
([`ar_data::data_migrations::run`](../crates/ar-data/src/data_migrations.rs)), after the schema
steps and the imports of the files from before the data layer and before anything reads the
data; nothing records that one ran, and they stay. So each is idempotent and cheap when there's
nothing to do: it finds the rows still in the old shape with one indexed query or a cheap scan
and converts only those, in a transaction, through `Run::apply`. The first `Run::apply` of a
start copies the database beside itself (`hub.db.v<version>-<unix seconds>.bak`), as a schema step
does; a start that converts nothing writes no backup. The copy is the safety net of that migration
only: once the app runs, the `storage` connector removes every such copy if this start's scripts all
went through and the database passes `quick_check` (`Hub::remove_backups`). Otherwise they stay for the
next start. Other files and folders beside the database, such as `backup-<date>/`, are never touched. A failing script is logged and the next one runs; each logs
how many rows it converted. With nothing to convert, the five scripts take about 6 ms together
on a 239 MB database (119 tasks, 91 threads, release build).

The rest of the code only knows the current shape: changing how something is stored is a new
script that converts the old rows, not a fallback where they're read. The files from before the
data layer are imported once each (`imported` entities) and keep their own versioned readers;
small settings files kept by `ar_store::durable` keep theirs too.

The action log (`actions` with their `changes`) is pruned at start and once a day
(`Hub::prune`): the operator's, agents' and bots' actions after 30 days, everything else
(connectors' reads, the app's own asks such as reading git again) after 24 hours, never past
the last commit the subscribers were told of, which the cross-process catch-up reads from.
The entities themselves stay (but for [the inbox](#the-inbox)'s old entries, forgotten at the same time); only the record of how they changed goes. Freed pages go back
with `PRAGMA incremental_vacuum` (the file is in incremental auto-vacuum since schema 5).

### Backups

**Back up** in Settings › Storage writes everything to one file, also once a day by itself
([`src/backup.rs`](../src/backup.rs), [`src/ui/backups.rs`](../src/ui/backups.rs)).

- **The file** ([`ar-backup`](../crates/ar-backup)) is a tar compressed with zstd, and with a password that encrypted by
  [age](https://age-encryption.org), so `age -d`, `zstd -d` and `tar -x` open it without Agent Hub. `backup.json` comes
  first (the layout's version, the app's, the schema's, the data folder's path) and `complete.json` last. A file that's cut
  off, changed, of something else or from a newer app is told apart (`Failure`). It's written as a `.part` file and takes
  its name once it's whole.
- **What goes in** is a list, never the whole folder: `hub.db`, `bots/`, `trash/`, `tasks/`, `reviewed/` and the
  `attachments/` of the threads' scratch pads. So the files that stand in for a keyring stay out, as do scratch pads,
  chats' own folders (`no-repo/`), repos and worktrees.
- **While the app runs**: `Hub::copy_to` copies the database as of one moment over a read connection, so no write waits
  for it, and the rest is read off the UI thread. The copy needs the database's size in the data folder meanwhile.
  Measured in an optimized build: 2.8 GB of very repetitive data in 3 s (6 with a password), the slowest write
  meanwhile 14 ms.
- **What's remembered** is one `backups` entity ([`ar_store::backups`](../crates/ar-store/src/backups.rs)): the last one,
  the daily files still kept (only those are ever removed) and whether there's a password. Without its password in the
  keyring no backup is written, rather than an open one.

**Restoring** is offered in setup while there's no chat, ticket or bot
([`src/backup/restore.rs`](../src/backup/restore.rs)). The backup is unpacked into `restoring/` and checked; then the app
starts again and, before it opens `hub.db`, moves it in place. Stopped anywhere, the next start goes on, or starts over
with the empty data. After the migrations and before anything reads the data, one action
([`ar_tasks::restored::Settle`](../crates/ar-tasks/src/restored.rs)) puts it to rest:

| What | Becomes |
| --- | --- |
| Every thread that isn't done, bots' too | Paused by "Agent Hub", with no end: what comes for it later (a notice, an answer, review feedback) waits as well, until the user writes in it or resumes it |
| Automations | Off, and the events waiting for them forgotten |
| What waited for Linear and GitHub | Failed, for the user to retry or discard. Other effects are retired, and connectors start without a cursor |
| Connections | Disconnected; their tokens are removed from the keyring too |
| Paths into the old data folder | Paths into this one, and the threads filed under them (bots', chats without a repo) under its key |

A new way to wake an agent needs nothing here as long as it goes through the thread's delivery, which a pause holds.

### Hosted items

A ticket, document or pull request that lives on a host (Linear, GitHub) carries one
[`Remote`](../crates/ar-tasks/src/remote.rs) (`host`, `connection`, `id`, `key`, `url`, `scope`, the provider's
updated time and when a pull last stored it); a local one carries none, so "local" is the absence of
`remote`. Comments, threads and submitted rounds carry a [`RemoteId`](../crates/ar-tasks/src/remote.rs) (`id`,
`url`) and a person's `accounts` hold, per host, a list of their accounts there. Two expression indexes
(`entities_by_remote` on host and id, `entities_by_remote_key` on the key) are the lookups; nothing else keeps
a link table.

A hosted row doesn't take a local number: its id is in a namespace of its own, the same `u64` with bit 40 set
(`TaskId::hosted`, `PullRequestId::hosted`), stored `h42` and `q42` beside `t42` and `r42` and numbered from
`hosted_task_counter` and `hosted_review_counter` ([`keys`](../crates/ar-tasks/src/keys.rs)). The bit is below
2^53 so the number is exact in any JSON reader, and ids are stored as their strings anyway. A hosted id never
shows: what shows is `Task::key()` / `PullRequest::key()` (`AH-155` or the key on the host; a hosted item whose
host hasn't answered yet shows the host's name), and `Tasks::key_of` / `review_key_of` where only an id is at
hand. Keys typed at the edge go through `keys::resolve_task` / `resolve_review`: the local forms, then the
remote key, then a ticket's `aliases` (keys it had on its host, and its `AH-N` if it was moved there,
as tickets once could be). The tools resolve their arguments that way before parsing them (`ar_tools::tasks::resolve_keys`) and show
answers with each hosted id as its key (`show_keys`).

**Documents** of Linear's projects are in the library in folders the sync keeps (`Folder::host`, `Folder::project`),
which `DocAction` refuses to change. [`hosted::documents`](../crates/ar-tasks/src/hosted/documents.rs) stores what's
pulled, against what Linear last had, and
[`hosted::linear_documents`](../crates/ar-tasks/src/hosted/linear_documents.rs) queues what's written here (see
[Integrations](integrations.md)).

**Private comments.** A comment on a hosted item goes to its host or stays here, which `private` says on
`Change::Comment`, `ThreadComment`, `PullRequestChange::Comment` and `Submitted`: written with the comment, only when
true, and never on a local item, where everything stays. The operator's are public unless wrapped in `Op::Private` (in
a round, `LineComment::private` and `ReviewReply::private`); a bot's, an agent's or the app's are private unless posted
for the operator. A thread is private when its first comment is, and then so are its replies, whoever writes them, and
whether it's resolved. Only comments without the flag are queued ([the outbox](integrations.md#push)). A private reply doesn't reopen a
thread on the host. Whoever hears of one is told that it's private and not to quote it on the host
(`sync::private_note`), and `task_get` and `pull_request_get` mark it. In a round that goes to GitHub each private thread
has a `Commented` event of its own, as GitHub's round replaces the one here. The migration
`2026_12_30_private_comments` marked what bots and agents had said before.

**Replies to a ticket's comments** ([`replies`](../crates/ar-tasks/src/replies.rs)). `Change::Comment.reply_to` names
the first comment of the thread, by its entry's number, so threads are one level deep as in Linear. `Op::Reply` wraps
a comment and names any comment of the thread: the data layer finds the first one, and makes the reply private if
either is. A reply pulled before its comment holds that one's id on the host until it's here. In tools a comment is
`c` and its number (`c12`). The ticket's page shows a thread on its first comment's card
([`comment_threads`](../src/ui/comment_threads.rs)).

**Files in hosted texts** ([`hosted::files`](../crates/ar-tasks/src/hosted/files.rs)). A host can't read a file
on this machine, so before a connector sends a text it uploads every file the text embeds and links it there,
in the place it had. That covers a pull request's comments, replies, reviews and description, and Linear's
comments, issue descriptions, project descriptions and updates. What stays local keeps its `files/…` links.

- Only kept files (`files/<id>/<name>`, which someone attached) are uploaded: an upload can't be undone. A
  text linking another path on this machine is refused, as is one with a file the host won't take (no write
  access, empty, GitHub's types and sizes). It stays unsent with the reason, like any refused change, and every
  file is checked before the first goes. What can be known is said in the status bar as the file is added. A file that
  isn't there yet is retried, as a new ticket's files are moved into place just after its send is queued.
- GitHub takes files at `uploads.github.com/user-attachments/assets` (what `gh … --attach` uses; not in the
  REST docs), with the connection's token and the repository's id. Linear's `fileUpload` gives an address to
  `PUT` the bytes to, which gets no key: it's another host.
- Each address is kept the moment it comes, as a `hosted_file` entity (address, host, scope, local copy), so a
  send that is cut off and tried again doesn't upload twice. Then, in one transaction, every unsent effect
  holding the link and the texts stored here are rewritten to the address, so what a pull brings back is what
  is here: no edit of someone else's, no override. A text written later with the local link of an uploaded file
  is given its address again (`as_hosted`).
- Each file is written in the form its host shows, by one function for new uploads and rewrites alike, so
  rewriting a text doesn't change it. An image is `![name](url)`, and so is a video on Linear. GitHub has no
  Markdown for a video player: a video on a line of its own is its bare address, in a paragraph of its own, and
  one in a sentence is a plain link. Reading it back, a bare GitHub upload address alone on its line is that
  file again. Linear's form for a video hasn't been confirmed against Linear.
- An uploaded file's address is drawn from its copy (`HostedFiles::localize`), never fetched, and agents and tools read
  it as the copy's path (`readable`).

**Other people's images and videos** ([`hosted::images`](../crates/ar-tasks/src/hosted/images.rs)). Images and
videos at Linear's uploads (`uploads.linear.app`) and GitHub's (`github.com/user-attachments/assets/`, as
Markdown, `<img>` or a bare address) are fetched, so they show without the UI ever going to the network. Images
elsewhere, and others' files, stay as written.

- Storing what a host said marks the images and videos of its open items as wanted: a `hosted_file` with no
  copy yet. Each fetcher looks through the texts stored before once, and again when what it finds changes (a
  number in its cursor).
- A connector of its own for each host (`linear-images`, `github-images`) gets them, four at a time, what's on
  screen first and videos after images, so a big file holds up no sync. A GitHub image in a Linear ticket is the GitHub one's, and the
  reverse; one whose host isn't connected waits.
- Credentials go to the exact `https` host only (`ar_http::is_at`), and `Http::download` follows a redirect by
  hand without them. Only PNG, JPEG, GIF, WebP, MP4, MOV and WebM up to 25 MB are kept, known by their bytes
  and named for them (`image.png`, `video.mp4`). One that can't be had is tried again
  after a minute, then twice as long each time, up to a day; an unreachable host counts against none.
- Copies live in the cache (`hosted-files/`), linked by their whole path; a lost one is fetched again at the
  next start. Agents read that path, and a text they write with it gets the address back
  (`HostedFiles::addresses`).
- Until a file is here, its box keeps its place and opens the address: the size of the `<img>` tag, else a
  default one (16:9 for what's written as a video) that it's fitted into until the page is opened again, so
  nothing moves.

**Images and videos in place.** One rule says what shows where it is
([`files::media_lines`](../crates/ar-tasks/src/files.rs)): an image or video written `![…]` anywhere, or linked
alone on its line (a line holding only such links counts). It's applied as texts are read, so stored ones need
no migration, and as an agent's text is kept. A video shows as a still with a play mark and its length, in a
16:9 box whose size never depends on the file, and a click opens it in the system's player. Stills come from
[`ar-video`](../crates/ar-video), which runs the machine's `ffmpeg` and `ffprobe` as processes (on `PATH`, or
in Homebrew's folders on macOS), only on local files, with the demuxer the file's bytes call for, for ten
seconds at most and two at a time. They're cached under `video-stills/`. Without ffmpeg a video has its box and
still opens.

### Sync engine

[`ar_data::sync`](../crates/ar-data/src/sync) runs one worker per connector against the shared
Hub. A worker pulls at its configured interval, or when the connector's `next_pull` says (asked
at the start, after each pull and after each batch of commits, for pulls that follow the data,
such as a usage limit's reset), or after a matching action or entity change. Commits wake the
worker at once; otherwise it checks the connector's availability once a second.
It applies pulled actions as `Actor::Connector` and saves the cursor after the batch succeeds.

Every commit wakes every worker, so what a worker does when nothing is due has to cost next to
nothing: `Hub::read` keeps its read connections (a new one reads the whole schema and its
statistics again, most of a CPU core across all the workers while agents stream), the `Context`
borrows the saved cursor until a pull replaces it, and a cursor stays small, since it's written
with the connector's state before and after every pull.

GitHub's pull walks each repo's list of pull requests, newest change first, once a minute, and
stops at the first page with nothing new (a 304, or rows older than the last pass saw). Once an
hour it walks the whole list, which is what notices a pull request that's gone or a push to its
base. The cursor keeps each page's ETag and only the rows that can matter: open pull requests
and those already stored.
Pull actions must be replayable if the app stops partway through a batch. Connectors report
availability to pause work offline or while sign-in is required.

A connector that talks to a web API sends every request through an `ar_http::pace::Pacer`, so a
sync is many small requests, spaced out and one at a time, which slow down as the provider's
rate-limit headers run low and stop for a while after its limit is reached. The pacer sleeps, so
it only runs on the connector's worker, never on the UI thread; a pull that fails stores nothing
and keeps its cursor, so the next one resumes where it was.

Each worker takes its outbox effects in insertion order. A retry holds the head of the queue
until its persisted deadline, with exponential backoff and jitter. Exhausted effects stay in
the outbox as failed. After an interrupted push, the worker can send the same effect ID again,
so the connector uses that ID to deduplicate remote writes. One engine holds the sync lock
for the database, and shutdown joins its workers.

Domain actions use `Tx::sync_field_effect` to queue a local edit to a remote-owned field.
A pull uses `Tx::reconcile_remote_field` in the action that stores the remote value.
Linear's pull compares the provider value with the first unsent edit's `was`, including
failed edits. When the provider changed the field, reconciliation retires the queued edits and
records an `OverrideNote` for each differing value. Readers query connector status through
`Reader::connector_states` and unsent effects through `Reader::unsent`
([Integrations](integrations.md#2-providers-and-connections)).

Settings → Integrations is the one place a service is set up, as a dialog that follows the
`connection` entity: a token goes to the keyring and a `TokenSaved` action, and the dialog moves on
when the connector's `Verified` (or `TokenRejected`) lands, so the UI reads local data only and never
waits on the network. What the user chooses stays on the `connection` (teams, which pull requests,
status maps) except what belongs to a repo: whether its pull requests sync from GitHub is a
`repo_sync` entity (`RepoSync`, keyed by the repo's folder, no row meaning on) written by
`ConnectionAction::SetRepo` and read by the GitHub pull and `StoreReviews`, so it needs no
connection and outlasts one. The `2026_12_15_github_repo_sync_per_repo` migration moved it from
the connection's `scope.repos_off`.

A request for the connector to read something is an entity the view writes as the app
(`git_request`, `review_git_request`, `git_content_request`, `merge_claim`), which triggers
the connector's worker; the connector's answer retires it in the same action that stores what
it read. A view shows that a request is in flight ("Updating…") from the request itself and
never waits on it. Where the line falls between hub.db and the cache: hub.db holds what views
list and decide on (refs, commit and blob IDs, file stats, commits, merge state), the cache
holds content addressed by its IDs (diffs, blobs), which never changes and is fetched again
when it's gone.

### Software updates

The updates connector checks on startup and every hour. It reads CLI versions and install
methods from the executables Agent Hub would launch, including settings overrides. Agent Hub checks
GitHub releases on its configured channel and offers releases that carry a verified AppImage.
Claude Code uses Anthropic's version marker on its configured update channel, and Codex uses the npm
registry's `latest` version. The connector writes offers as `software_update` entities in the
existing Hub store. A failed network check keeps the last offer for the same channel if the installed
version still needs it. The status bar and Updates dialog observe the local offers.

A check and an update also write each agent's installed version (`installed_version`). The workspace
follows it, and when it differs from the version it detected it detects the agents again, as after a
path setting changes, hands them to the running connectors and the threads not started yet, and asks
those that changed what they offer. So an update shows without a restart, one made by hand within
the hour.

An Update click rechecks the installation before running its local updater. Native Claude Code
runs `claude update`, and npm Codex uses the Node and npm beside its launcher. Agent sessions are
left running.

After a check, the connector starts that same update (`install_with`, behind the click's `install`)
in the background for each Claude Code or Codex offer whose install method can be updated, unless
the user turned off Settings → Models → Claude → "Update Claude Code and Codex automatically" (`general.auto_update_agents`,
on by default). A tool has one background update at a time, and the shared lock keeps it from
running beside a click or a check. Running sessions stay as they are; new ones start the new
version. A success removes the offer and a failure leaves it for a click, each said in the status bar
(`update::finished`); the next check that finds the offer starts the next attempt. Agent Hub's own
update and installs the app can't update stay offers. The AppImage updater stages the new image and its checksum beside the current one,
keeps the previous file and atomically replaces the launch path. The app quits through its normal
shutdown so the new image can launch with the same arguments. Installable GitHub releases contain
only the Linux x86-64 AppImage.

### The Claude Agent SDK

Claude Code's adapter (`agent-hub-acp claude`) needs Anthropic's Claude Agent SDK, which the app may not pass on, so
the app downloads it from Anthropic's npm package for users who have Claude Code.
[`adapters/README.md`](../adapters/README.md) has the contract with the adapter, and `adapters/claude-agent-sdk.json`
pins the version, address and SHA-512, compiled into the app.

[`ar-claude-sdk`](../crates/ar-claude-sdk) keeps it in `claude-agent-sdk/<version>` in the data folder. It downloads
with `ar-http` (so `curl`, with the proxy the environment names), checks the SHA-512 before reading anything of the
archive, refuses one with a link or a path outside `package/` before writing any of it, unpacks into `.partial-…`
beside the folder and renames it into place. Nothing of the package is run. An `Sdk` holds a shared lock on
`<version>.lock` for as long as it's kept, and another version's folder is removed only once nobody holds its lock.

[`src/claude_sdk.rs`](../src/claude_sdk.rs) runs it. `SdkConnector` is on the sync engine only while Claude Code is
among the installed agents: without it nothing is asked for, and setting its Command or a detection that finds it starts
the engine again with it. It tries at once, then again by itself, every 5 to 30 seconds without a connection and after 1
minute to 1 hour when it failed in another way; once it's there it looks every hour. Whoever starts an agent on the
adapter awaits `claude_sdk::ready`, which answers at once when the SDK is there and otherwise waits for the one download
under way or starts it, on a thread of its own; dropping the future ends its download. While the SDK isn't there, a
`claude_sdk_pending` entity says that it's downloaded or why it couldn't be, and Settings > Models has a row for it. A
try by itself leaves a failure said until one works, so the row doesn't flicker.

A chat or ticket on Claude Code that starts before it's there waits (`ThreadRunner::may_start`,
[`src/runner/starting.rs`](../src/runner/starting.rs)): its messages stay in the thread's queue, not held, so a restart
takes the wait up again, and a bar over the message box says that it's downloaded, or why it couldn't be, with Try
again. It goes on once its own ask is answered, or once `claude_sdk_pending` is gone, whoever's try that was. The
session holds the `Sdk`, and with it the lock (`Session::hold`). An `agent-hub-acp` that ends with 78 found the SDK
damaged: it's downloaded again once (`claude_sdk::repaired`, one download for all that found it) and the turn's message
goes to a new session; when that fails too, the turn does.

In the UI checks the pinned version is there from the start (from the archive `adapters/fetch-sdk.sh` keeps in
`target/`, which the app's own tests use too), and `AR_TEST_CLAUDE_SDK_PIN` (debug builds) names another
pin, served by `scripts/fake-npm.py`.
`cargo test -p ar-claude-sdk -- --ignored` downloads the real one and starts the adapter with it.

## Workspace crates

The dependencies column lists direct dependencies within this workspace.

| Crate | Owns | Depends on |
| --- | --- | --- |
| [`ar-repo`](../crates/ar-repo) | Git access, workspace and branch information, branches and other refs (`refs`), the commit graph (`graph`) and the search of its commits (`search`), one commit in full (`commit`), what isn't committed (`working`), changes and diffs, file indexing and path matching, finding text in files for the global search (`grep`, a `git grep` run on demand, with no index), the commands that start a repo's app as the files of a folder or a commit say (`start`), who made the commits the main branch doesn't have (`makers`), filesystem watching, and making (for Agent Hub's own agent), inspecting and removing worktrees. Git reads use `git --no-optional-locks`. | None |
| [`ar-agents`](../crates/ar-agents) | CLI detection, the `Adapter` and `Protocol` interfaces, process sessions and supervision, neutral events and transcripts, permission policy, message delivery, and the MCP servers a session is launched with (`mcp`). | None |
| [`ar-acp`](../crates/ar-acp) | The Agent Client Protocol client, which runs Claude Code's and Codex's sessions. See [Claude Code and Codex over ACP](#claude-code-and-codex-over-acp). | `ar-agents` |
| [`ar-claude`](../crates/ar-claude) | Claude Code readiness and repo history, reading Claude's own configuration (never writing it), a session's MCP configuration (`mcp`), typed stream-JSON messages, and translation between Claude Code and `ar-agents`. | `ar-agents` |
| [`ar-claude-sdk`](../crates/ar-claude-sdk) | The Claude Agent SDK, downloaded from npm by its pin, checked, unpacked and kept by version. See [The Claude Agent SDK](#the-claude-agent-sdk). | `ar-http` |
| [`ar-codex`](../crates/ar-codex) | Codex readiness and repo history, reading Codex's own `config.toml` (never writing it), a thread's MCP settings (`mcp`), typed `codex app-server` JSON-RPC messages, and translation between Codex and `ar-agents`: one server per session, a thread per conversation, a turn per message; worktrees made with git. | `ar-agents` |
| [`ar-pi`](../crates/ar-pi) | Agent Hub's own agent: the messages of its helper (`helper/`, see [Agent Hub's own agent](#agent-hubs-own-agent)), typed (`wire`), and their translation to and from `ar-agents`: one process per turn. | `ar-agents` |
| [`ar-tools`](../crates/ar-tools) | The app-provided MCP server, the gateway to the user's MCP servers and its MCP client (`gateway`), workspace tools, task tool definitions, argument parsing and carrying out (`tasks::carry_out` over a `TaskBase`), the process tools' definitions and answers (`processes`), and local IPC for requests the app handles. | `ar-agents`, `ar-data`, `ar-pty`, `ar-repo`, `ar-store`, `ar-tasks` |
| [`ar-pty`](../crates/ar-pty) | Long-running commands in a pseudo-terminal each (`run`: a process group of its own, output appended to a log file, SIGTERM then SIGKILL to the group, stopping them all at quit), reading a PTY's output into styled lines as a terminal shows them (`screen`: ANSI colours, carriage returns, erased lines), a log's last lines or what came since a cursor (`log`), the local address a server shows (`url`), the shells of the terminals the user opens (`session`), a terminal's screen and scrollback over `alacritty_terminal` (`terminal`), and what a key sends to a terminal's program (`keys`). | None |
| [`ar-data`](../crates/ar-data) | The data layer: one SQLite database (`hub.db`) of typed entities, written only through actions (one transaction each, with a change log and an outbox of effects for the sync engine), read through readers, with subscriptions to each commit's changes, versioned migrations that back the file up first, and the runner of the app's data migrations (`data_migrations`). Domains move into it one at a time; the first is the agents' usage. | `ar-agents` |
| [`ar-backup`](../crates/ar-backup) | The file a backup is: writing it, with or without a password, unpacking it, and saying what's wrong with one. See [Backups](#backups). | None |
| [`ar-store`](../crates/ar-store) | Settings and XDG paths, thread metadata and transcripts, pending messages, repo permission rules, reviewed marks, the app's MCP servers (`mcp`), git state and worktree removals (`git_data`), repos' refs, commit graphs, uncommitted changes and fetches (`git_refs`, `git_graph`, `git_search`, `git_working`, `git_fetch`), the sweep of the agents' worktrees (`worktree_sweep`), the clean-up of old scratch pads (`storage_sweep`), the processes agents and bots start (`processes`), how repos' apps are run (`apps`), and durable file helpers. | `ar-agents`, `ar-repo` |
| [`ar-tasks`](../crates/ar-tasks) | The task model and the pull requests on tickets and threads (`review`), state changes, role permissions, queries and history, kept in the data layer as entities changed by `TaskAction`s (`data`), reviewed marks and review drafts with their `ReviewAction`s (`reviews`), and the one-time import of the files from before (`legacy`). Its sync rules translate between task changes and thread events; `routing` checks usage for manual continuation offers, and `routing_history` records what ran on each ticket and how the work turned out. See [Routing](#routing). | `ar-agents`, `ar-data`, `ar-doc`, `ar-repo`, `ar-store`, `ar-video` |
| [`ar-video`](../crates/ar-video) | What kind of video a file's bytes are, and, through the machine's `ffmpeg`, its length and a still of it. | None |
| [`ar-syntax`](../crates/ar-syntax) | Syntax highlighting for every view that shows code: languages from file names, code fences, shebangs and commands; syntect's parse named with the theme's highlight names; a cache by content, parsing that carries on as a text grows, and diff rows with each hunk side parsed apart. The app colors it from the theme (`ui::syntax`). | None |
| [`ar-doc`](../crates/ar-doc) | The document model behind the rich-text editor (`ui::doc_editor`): a document as a flat list of blocks (paragraphs, headings, list items, quotes, code, rules; tables, HTML and the rest ride along as source) with inline marks, read from Markdown (`parse`) and written back (`serialize`), and an `Editor`: a document with a selection, undo history, and the editing operations (typing, Markdown shortcuts, Enter, Backspace, marks, links, indent, copy and paste). | None |
| [`ar-profiles`](../crates/ar-profiles) | Repo Git identities, GitHub commit author lookup and avatar caching. | `ar-data`, `ar-store`, `ar-tasks` |
| [`ar-voice`](../crates/ar-voice) | Voice input: recording the microphone with the system's recorder command (`recorder`), WAV sizes and checks (`wav`), the `Transcriber` trait with a fake for tests, which transcriber the picked agent gets (`choose`: no agent offers speech-to-text to other apps, so it's OpenAI with the user's key), and OpenAI's transcription and cleanup through `curl`, the key on its standard input (`openai`). | `ar-agents` |
| [`ar-windows-launcher`](../crates/ar-windows-launcher) | `Agent Hub.exe`, a program of its own that starts the app on Windows with a hidden console, which the commands it runs share. | None |
| [`agent-hub`](../Cargo.toml) | Desktop startup, the processes connector (`src/processes.rs`), repo discovery, adapter selection, thread runners, the workspace and its GPUI views, the system keyring (`src/keyring.rs`), the MCP servers' secret values and import (`src/mcp.rs`), voice input's OpenAI key and recorder (`src/voice.rs`), and the entry points of the app's MCP tool server (`--mcp-tools`), gateway (`--mcp-gateway`) and server launcher (`--mcp-env`). | `ar-acp`, `ar-agents`, `ar-backup`, `ar-claude`, `ar-claude-sdk`, `ar-codex`, `ar-pi`, `ar-pty`, `ar-repo`, `ar-doc`, `ar-store`, `ar-syntax`, `ar-tasks`, `ar-tools`, `ar-video`, `ar-voice` |

[`src/agents.rs`](../src/agents.rs) maps detected agents to adapters. The
views in [`src/ui/`](../src/ui) consume agent-neutral events and transcript items.
Claude-specific wire types stay in [`ar-claude`](../crates/ar-claude/src/wire.rs).

## Profiles and avatars

[`ar-profiles`](../crates/ar-profiles) returns an immediate snapshot of the
operator's profile and an async channel for later ones. It reads effective Git
configuration, disk cache entries and GitHub data on background threads. Operator
profiles use the repo's Git name and email and enrich them with the account returned by
`gh api user`. The GitHub display name fills in an unset Git name. The library
uses the GitHub CLI's existing credentials.

Who makes commits is known by address, not by commit: a `git_author` entity
([`ar_tasks::git_authors`](../crates/ar-tasks/src/git_authors.rs)) for each one, in lower case, with
the first full name seen in its commits, the GitHub account (login, name and number) if GitHub knows
it, that account's picture and when it was last looked up. `Profiles::authors` finds them. In a repo
with a github.com fetch remote (`origin` before others) it takes one commit for each address without
an account, the oldest listed, as the newest may not be pushed yet, and asks GitHub whose they are, in
GraphQL batches of 25 through `gh`. The account's number is read from its picture's address. A
GitHub noreply address names its account itself. An address is looked up at most once a day; one whose
account is known only has its picture fetched again. Without an answer (offline, no `gh`, signed out)
nothing is stored. An author isn't a person: nobody can assign them, and they're in no picker. What's learned of one may
tell that two people are one, or whose the address is ([Tickets' people](#tickets-people)).
Initials are generated locally with a stable palette index derived from a key the caller gives.

The caller supplies the cache directory. It holds a versioned JSON record of the
signed-in account, and 64-pixel PNGs under `avatars/<login>.png`. Avatar downloads use `curl`.
The account and images are refreshed after one day, with stale entries available offline. The library
reuses the store's atomic file writes. An update can repeat an image path when
the image at that path has been refreshed.
`Profiles::picture` keeps the picture of an account at an address GitHub gave
(`avatars/account-<hash of both>.png`), fetched once: the GitHub connector stores
that file as a person's avatar when it reads a pull request.

The app reaches it only through the data layer ([`ar_profiles::data`](../crates/ar-profiles/src/data.rs)):
it asks (`ProfileAction::Ask`, a `profile_request` for the operator in a repo, again now
on Settings' refresh, or for the authors of commits, which join those still waiting there), and the
`github-profile` connector on the sync engine answers each request as `operator_profile` and
`git_author` entities; it also looks every known operator up again each hour. The graph, a commit's
panel, a file's history, the commit search, Files and a pull request all ask through
`ui::avatar::look_up_authors`, which passes on only the addresses due, and one without an answer again
after an hour at the earliest. The workspace follows both through `Live` queries into the people
every view draws (`ui::avatar::People`); the pictures stay files in the cache, which the entities name.

Who someone is on screen has one answer, in [`ui::avatar`](../src/ui/avatar.rs): `name` and `face`
take a `Who`, either a party (a person or bot of a ticket or pull request) or a commit's author as
Git has them. An author's address, in any case, is looked up among all the people's `emails` and the
operator's own (each repo's `user.email`); a match is drawn as that person. The operator is "You" everywhere,
with one face for every repo, and `name_in_full` adds their Git name for hover cards and tooltips.
Any other author keeps the name in the commit, with the picture of their `git_author`, if any.
A person's own picture comes first, then the one of their address, then initials, whose color goes by the person's id, or by the address of an author nobody knows.

A bot's avatar is its own: a tile drawn from its id ([`ar_store::bot_avatar`](../crates/ar-store/src/bot_avatar.rs):
one of 240 looks, from an FNV-1a hash of the id, so renaming keeps it), another of those looks,
or a picture. The `bot` entity holds only the choice, as an optional `avatar`
(`BotAction::SetAvatar`, which a bot may apply to itself only); `Save` keeps it. A new bot whose
look is taken, by a bot in use or in the trash, is stored with the first free variant. A picture
is cropped to a 128px square PNG ([`ar_profiles::picture`](../crates/ar-profiles/src/picture.rs))
in `avatar/` of the bot's home, so it goes to the trash and back with it. The workspace follows
the bots, deleted ones too, into `ui::avatar`, from which `face` draws every bot.

## Git state

The views never run git. A workspace folder's branch, base, changes (with their diffs) and
commits since its base are a `git_state` entity per folder ([`ar_store::git_data`](../crates/ar-store/src/git_data.rs)),
written by the `git` connector on the sync engine ([`src/connectors.rs`](../src/connectors.rs)),
which reads the folders the app asks for (`GitAction::Ask`, a `git_request`): as a folder
opens and whenever its repository's files change (the watcher, on its own thread, once the
first read named the git folder; it watches the shared refs too, so a branch moved anywhere,
checked out or not, reads again). A repo's `Folder` is kept while the repo is open; any other
(a worktree, a chat's own folder) only while a thread, panel or pull request holds it, and its watch
goes with it (`ui::files::Folders`). The same connector reads pull requests (see Pull requests, Git through
the connector). The `Folder` model follows its folder's entity through a
`Live` query, so the changes panel, the header's and message box's branch chips and the
commits list show what was read last at once, offline too.

A linked worktree's read also says whether it could be removed without losing anything (its
changes committed, its commits landed). Landed means in a base (the main branch or the branch
the main checkout is on, or their `origin/` copies) by ancestry, by patch equivalence
(`git cherry`: every commit cherry-picked or rebased), because merging it into the base would
change nothing, or because its whole change is one of the base's commits (patch id: squashed,
the base changed since over the same lines); or pushed ([`ar_repo::worktree`](../crates/ar-repo/src/worktree.rs)).
A thread deleted, or whose ticket is done or cancelled, is *settled*: its commits only need to be
on a branch (`Rule::Settled`). Ignored files (build output such as `target/`) never count.

Removing a thread's worktree is `GitAction::RemoveWorktree`: it records a `worktree_removal`
(pending) for the thread, with its branch, and queues an effect in the same transaction; the git
connector checks again, removes it (`git worktree remove`; its branch stays, and the app never
commits, rebases or deletes branches) and records what happened with the repo's folder read
again (`GitAction::Removed`): done, the threads that worked there are back in their repo's
folder (their `workspace` cleared); kept, why (`Kept`: so many uncommitted changes, commits not
landed, or commits on no branch); failed, the message. The user asks from a done thread (the
menu's Remove worktree, which needs it landed, or a kept worktree's Remove, confirmed, which
forces it). The app asks by itself (`How::Done`, `auto`) for a thread that is done, as the
workspace follows the threads and tasks (`ui::worktrees`): only for a worktree an agent made
(under `.claude/worktrees`, `.codex/worktrees` or `.agent-hub/worktrees`), once per time the thread is done, and again
when its ticket settles a worktree kept for unlanded commits. The connector carries an app's
removal out only while its thread is still done and no other thread that isn't works there
(`git_data::still_wanted`), and treats its work as settled if the ticket is done or cancelled by
then. A deleted chat's removal is queued in the deletion's own action. Each runner follows its
thread's `worktree_removal`: pending, it ends its idle session; done, it moves to the repo's
folder; kept, the chat shows "Worktree kept: …" with Open folder and Remove; failed, the user who
asked sees an error. When the thread's agent runs again, the runner makes the worktree again at
the same path from its branch (`worktree::restore`, `GitAction::Restored`).

The `worktrees` connector sweeps ([`ar_store::worktree_sweep`](../crates/ar-store/src/worktree_sweep.rs)):
on its own worker, at start and once a day for every repo, and for a repo when Clean up now in a repo's settings tab in Repos
asks (`SweepAction::Ask`, a `worktree_sweep` request). It lists each repo's
worktrees in the agents' folders and decides each with `verdict`: one a thread that isn't done
works in (running, paused or waiting) stays; one no thread owns stays while an agent holds its
lock (Claude Code's lock names its pid) or if git recorded a change in it in the last day; any
other goes if the safety rule allows (settled if its thread's ticket is). What it decides lands as
one `SweepAction::Swept`: `remove_worktree` effects for the git connector (with pending records
for their threads), kept records for done threads, and the repo's `worktree_summary` (the
worktrees left and the disk each takes), which Settings shows and which a removal updates. It
logs what it removes.

The `storage` connector ([`src/storage.rs`](../src/storage.rs), with the rules in
[`ar_store::storage_sweep`](../crates/ar-store/src/storage_sweep.rs)) cleans up old scratch pads the same way:
on its own worker, at start, once a day and when the user clicks Clean up in Settings › Storage. It goes
through the threads in the database, never through folders found on disk. `verdict` says whether a pad is
cleaned: its thread worked on or planned a ticket, now or before (`ar_tasks::data::work_by_thread`); every such ticket has been
closed, and the thread quiet, for 14 days; it isn't a bot's chat; nothing runs, waits or is queued in it; and
nothing names the pad. For the last, `Mentions` looks for the folder's name (`<thread>.scratch`) in every
entity and conversation item (`Reader::bodies_with`) and in the files of the bots' homes. Tool calls and the
kinds in `INTERNAL` (sessions' own entries, git readings) are left out, since they name a pad whenever an agent works in
it, and so is the sentence that tells a ticket's agent of its own pad (`ar_store::threads::SCRATCH_PAD`); **a new kind counts by default**, so add one there only if it does the same. `doomed` lists what goes from
a pad: all but documents, pictures and `attachments/`, which stay unless they're inside build output, installed
packages or a copy of a repository. Links are never followed.

A sweep lands as `StorageAction::Swept`, with the `storage_summary` Settings shows. Until the user's first Clean up
(`storage_clean_up`) it only measures; from then on each sweep queues an effect a pad. The push asks every rule again
just before it removes, reading only what was written since for what names the pad, and stops if the thread starts;
the next sweep finishes what one left. To list what a sweep would do on real data without touching it, run the ignored test
`plans_a_sweep_of_a_data_folder` with a copy of the database.

Repos shows a repo's commit graph, which follows the same path in these parts:

- **Refs.** With each folder read of a repo listed in Repos, the git connector reads its branches with
  how far each is from its upstream, its remotes, tags, worktrees, stashes and `HEAD`
  ([`ar_repo::refs`](../crates/ar-repo/src/refs.rs)) into a `git_refs` entity
  ([`ar_store::git_refs`](../crates/ar-store/src/git_refs.rs)), written only when something moved. A
  remote's URL is kept without a user name or password, refs outside branches, remotes and tags are
  left out, and a list holds at most 5,000. `tips` hashes the commits the graph starts from (those of
  every ref and worktree, `HEAD`, and the ones stashes were made on, with the shallow file) and which
  of them is `HEAD`, so it names the graph they give.
- **The graph.** Its rows are pages of 500 commits in the content cache (`graph1-<tips>-<page>`), each
  commit with its lane and the lines through its row ([`ar_repo::graph`](../crates/ar-repo/src/graph.rs))
  and each page with the lanes open at its end, which the next goes on from. The first lane is kept
  for the way from the uncommitted changes, over the graph, to `HEAD` (`Lanes::over`), so whether there
  are any changes no row. `git_graph`
  ([`ar_store::git_graph`](../crates/ar-store/src/git_graph.rs)) says how far it was read. The view asks
  for more as it scrolls, or on to a commit that was picked (`GraphAction::Ask`, a `git_graph_request`),
  only while the graph is on screen. A connector of its own (`git_graph`) answers, so a long history
  holds up nothing pull requests wait for. When the tips move, the graph is read again as deep as the
  reader is, at most every 2 seconds, and the one shown stays until the new one's pages are there.
  100,000 commits are listed at most.
- **Searching.** The field over the graph asks for the commits that hold what's typed (`SearchAction::Ask`), as a
  `git_search` entity per repo ([`ar_store::git_search`](../crates/ar-store/src/git_search.rs)): the query, whether
  it's of text or paths, and what was found, 500 commits at most. A new query takes the entity over, so an answer
  counts only for the one there now, and the view shows none but that of what's typed. The `git_graph` connector
  searches on a thread of its own beside the graphs, one search at a time, and kills git as soon as its query isn't
  wanted any more: replaced, left, or no longer on screen while it ran. When the tips move, the same query is asked
  again and what was found stays until the answer. Git only lists the commits, with their messages or the names of
  their files, and [`ar_repo::search`](../crates/ar-repo/src/search.rs) does the matching: nothing typed reaches git,
  and in a repo of 30,000 commits it takes less time than git's own path patterns. Case never counts. An author's
  address is searched only for a query with an `@`, as most commits of a repo share a domain. Merges aren't listed
  by path.
- **Fetching.** The button in the header, while the graph shows, asks for a fetch of the repo's remotes (`FetchAction::Ask`, a
  `fetch_request`). While the graph is on screen in the window in use, so does the view itself, for those last
  fetched over 5 minutes ago (`AskDue`), unless that's off in the repo's settings (`auto_fetch`). A connector of
  its own (`git_fetch`, [`ar_store::git_fetch`](../crates/ar-store/src/git_fetch.rs)) runs them, each remote on a
  thread of its own and for 2 minutes at most, so one that hangs holds up nothing, and keeps how it went as a
  `remote_fetch` per remote. After an error the remote isn't fetched by itself until the button works.
  [`ar_repo::fetch`](../crates/ar-repo/src/fetch.rs) keeps it to what's safe to do unasked: **only refs under
  `refs/remotes/` move, and none is deleted**. It takes only the remote's refspecs that write there (a mirror is
  refused), brings in no tags, leaves `FETCH_HEAD` alone and runs no hook, set in a folder or in the configuration.
  It uses the user's own credential helper or SSH agent, with every prompt turned off. Git's own output can hold
  an address with a password, so it's neither stored nor logged: a failure is said in the app's words, or with
  git's last line where that has no address in it. Branches no longer on the remote (`git remote prune --dry-run`)
  are listed apart. "Fetched 4m ago" is the newer of the app's fetch and `FETCH_HEAD`, which counts when it lists
  every branch rather than one.

- **Uncommitted changes.** The files in conflict, staged and changed since, untracked ones with them, are a
  `working_tree` entity per repo ([`ar_store::git_working`](../crates/ar-store/src/git_working.rs), read by
  [`ar_repo::working`](../crates/ar-repo/src/working.rs)), of the folder listed in Repos only. The view asks
  (`WorkingAction::Ask`, a `working_request`) as it comes on screen and whenever the repository's watcher reports a
  change, and not at all while neither the graph nor one of their diffs shows. A connector of its own (`git_working`)
  answers, resting 2 seconds between reads, or ten times as long as the last one took (a minute at most). It keeps
  1,000 files of each kind and counts the rest, and writes only what changed. Lines are read only for the file whose
  diff is open: a `working_diff` entity names it in the cache (`work-<hash>`), where the next takes its place.
  Files over 4 MB are never read for their lines, there or in a commit (`core.bigFileThreshold`). The index is
  never written, and opening a file doesn't wait for the rest.
- **The branch dropdown.** [`ui::repo_branches`](../src/ui/repo_branches.rs) lists what `git_refs` holds in the header,
  beside the repo's name, in one searchable list: every section is searched whole, and only the rows on screen are drawn.
  Picking a row goes to its commit in the graph (`RepoGraph::go`) and never checks anything out, so the button names
  what `HEAD` is on. While it's open its rows stay as they were, and only what they say follows the refs.
- **What a branch belongs to.** [`ui::repo_links`](../src/ui/repo_links.rs) matches branches, worktrees and
  commits with pull requests, tickets and threads in one pure function, from the tasks and threads the workspace has
  in memory: nothing is read from Git or a host for it, and nothing is stored. A pull request matches its head
  branch, and the commit it became. A ticket matches where its worker's and planner's threads worked. A thread
  matches its worktree's folder and its last branch, or the branch its `worktree_removal` names once the worktree is
  gone. The default branch matches no thread, and a bot's thread shows as its ticket alone. Branch names count only
  within the repo. It runs for a repo whose graph or branch dropdown shows, when the tasks, threads, removals or refs
  changed since (`From`), and the rows look up what it found.

A file's history is a `git_history` entity per repo and file
([`ar_store::git_history`](../crates/ar-store/src/git_history.rs)), the commits read so far,
asked for a page at a time (`GitHistoryAction::Ask`, a `git_history_request`) and read by the git
connector, again when the repo's `HEAD` moves. A file opened from a commit (`HistoryOf::from`) starts at
`HEAD` too, read as far as that commit, unless `HEAD` hasn't that commit or no longer has the file: then it
starts at the commit, as a row of its own, which never changes. The connector decides which, and the 30 read
last are kept of a repo. A commit's tab keeps the history it was picked in (`RepoTab::Commit`), so its
neighbours take its place in the tab. What a commit says, with its files and their counts
(3,000 at most), is `git_content`'s `Info` content (`info-<commit>`), and what it changed in one file its `File`
content (`file-<commit>-<hash of the path>`), both read by [`ar_repo::commit`](../crates/ar-repo/src/commit.rs)
against its first parent. The pull request screen keeps to whole ranges and commits (`Range`, `Commit`). The tabs (`repo_tabs`), and where each repo's graph
was left (`repo_views`), are kept in the sidebar's UI state.

What still runs outside the data layer, and why: the agents' sessions (the runner drives each
agent's CLI under the supervisor; that's what a thread is), the repository watcher (it watches
files and lists what git ignores, on its own thread), finding repos at the first run (it reads
the agents' history and git's main checkouts, off the UI thread), Settings > Storage's folder
sizes and Clear (the app's own folders, off the UI thread), and reading the repo's files for
the file tree, file views and diffs (the user's files, shown as they are). The updater (curl and
its script) isn't wired to the UI yet; when it is, it belongs in a connector's effect.

## Pages and their paths

Each section of the rail has its own page: a bot, a chat, a tickets view, a project, a repo, or a
list with what's picked in it (`ar_data::ui_state::SectionPage`). A ticket, a pull request, a
document, a bot's thread, a process's output and a file open over it (`PageStep`), one from another,
each filling the main area. That's the section's path (`Trail`), kept for every section in the UI
state (`UiState::trails`), so the rail finds each as it was left, also after a restart.

- [`ui::trail`](../src/ui/trail.rs) has the rules, as plain data: a page opens at the end of the
  path, or goes back to itself if it's in there already (the section's own page counts); the next file
  of a chat replaces the one shown; what's gone leaves; and a path belongs to the page under it,
  so with another chat or project there it's empty.
- [`ui::pages`](../src/ui/pages.rs) shows them. `WorkspaceView::page_on_top` is the page on screen
  when it isn't the section's own: everything that asks what the user sees goes through it. What's
  clicked in the content area opens with `open_page`; the search and Next pull request
  with `open_fresh`, in the page's own section with nothing before it; picking something in a sidebar
  empties its section's path (`leave_pages`). A page is made when it's first shown (`prepare_page`) and
  its state (`Pages`) lives while it's in a path. Pull requests share one screen with their own
  section.
- `drop_gone` takes what was deleted out of the paths when tickets, documents, threads or processes
  change, and once at the start.
- [`ui::breadcrumbs`](../src/ui/breadcrumbs.rs) draws the path in the title bar.
- Escape goes to what's open in the page first (a picker, a dialog, the find bar, a text box), then
  one step back, however long it's held (`Pages::watch_escape`). Stop Turn has the same key and passes
  it on while a page is on top, so the turn of a chat under a page isn't stopped by it.
- What's open in the inbox is the first page of its path, over a section page that's always plain. Escape from it goes to
  the list and leaves it open (`back_to_inbox`).
- A chat under a page isn't on screen (`visible_chat`): what comes in it is news of [the inbox](#the-inbox).

## Repos and agent sessions

Agent Hub suggests Git checkouts during setup. Opening a new folder through setup, the repo
picker or the command line checks for a Git worktree. A folder outside Git is added after the
operator confirms `git init` and it succeeds. Older saved folders keep their paths, chats and
settings and get the same offer when opened. Chats with **No repo** still use their own folder
under the app's data directory.

The thread runner passes one repo workflow section from `ar_tools::mcp::session_prompt` to Hub through
`system_prompt`, in chats, tickets and bot sessions in Git. Repo instructions come first. The section covers
branches and worktrees, committed work, rebasing before review and merge, squash-merging after approval and
pushing only when asked.

**Claude Code and Codex run as the user has them.** A chat or ticket on one of them gets no `system_prompt`: its
own prompt, instructions, skills, hooks and MCP servers are what they are in a terminal. What it's given is the
app's tools and the [gateway](#the-gateway), its scratch pad as an extra folder and the permission mode. What it has
to know of the app is where it needs it, so put a new text there and never in the prompt (`added_prompt` in
`src/runner.rs`):

- **A tool's description** says when and how to use it: [cards](message-cards.md) in `show_cards`, asking for a review
  again in `pull_request_open`, resolving its threads in `pull_request_comment`.
- **A ticket's first message** (`ar_tasks::sync::task_message`) says where to work and where the thread's scratch pad is,
  and ends with how to finish (`finishing`): commit on the worktree's branch, then `pull_request_open`, or
  `task_complete` when it works for a bot. Hub's prompt has the folders, so its tickets don't repeat them.

A bot on one of them gets its own part alone (`bot_prompt`: who it is, its instructions, its memory, how it works), after
the agent's prompt.

## Processes

Agents and bots start what keeps running after their turn (dev servers, watchers, a local stack)
through the app, with the `process_*` tools, rather than as background shell jobs the user can't
see or stop. The app owns them: each runs in a pseudo-terminal of its own, as a child of the app,
leading a session and process group of its own ([`ar_pty::run`](../crates/ar-pty/src/run.rs)).

- **Records.** A process is a `process` entity (`p1`, `p2`… from the `process_counter`) in
  [`ar_store::processes`](../crates/ar-store/src/processes.rs): the thread that started it, its
  name, command, folder and environment, its status (starting, running, stopping, exited, failed),
  pid, exit code or signal, why it was stopped, when it started and ended, the local address it
  showed, and which start of it this is (`run`). `ProcessAction`s change them: `Start`, `Restart`
  and `Stop` (the operator, the app, any bot, and the agent of the process's thread) are written
  first and queue a `process_start` or `process_stop` effect (`{id, run}`) for the `processes`
  connector; `Started`, `Failed`, `Url` and `Exited` are the connector's alone, and what it says
  of an earlier run is ignored. A process with `wake` tells its thread's agent when it ends: its end sets
  `notice`, and `follow_commands` sends the message, with its last lines, and notes it as `Told`, so it's told once,
  also in the middle of a turn or after a restart. That's `process_start` with `wake`, for any agent, and
  `Background`, Hub's `bash` with `background` (see [Agent Hub's own agent](#agent-hubs-own-agent)), which keeps the
  shell it runs in too. A command of a bot's turn that shows is one too, with `held` while the turn
  waits on it and `seen`, how much of its output the bot was given (`Hold`, `HandOver`): it's listed only while it
  runs, under the others, doesn't open a bot's column by itself, and is never started again.
- **The connector** ([`src/processes.rs`](../src/processes.rs)) carries a start out only while
  that run is still starting (a stop before it started ends it at once), spawning it through
  `sh -c` (`cmd /C` on Windows) in its folder with `TERM=xterm-256color`. Its output is appended to
  `processes/<id>.log` in the data folder; the first local address in it (`localhost`,
  `127.0.0.1`, `0.0.0.0` or `[::]` as `localhost`) is recorded. A stop sends SIGTERM to the group
  and SIGKILL to what's left after 5 seconds (`taskkill /T`, then `/F`, on Windows); when a process
  ends by itself, what it left in its group is killed. Its end is recorded with its exit code or
  signal.
- **Lifecycle.** Marking a thread done (`MarkDone`, `SetState` or `Save` with the done state) or
  deleting it stops its processes in the same action (`processes::stop_thread`). As the app quits
  it records every live process as stopped by that (`ProcessAction::AppQuit`), stops them all (3
  seconds' grace) and says how many in a desktop notification; nothing is kept across restarts. At
  start the same action marks what a run that ended without quitting left, and the processes ended
  over 7 days ago go, with the logs not written to for 7 days. A worktree a live process runs in
  isn't removed by the app (`git_data::still_wanted`), and a removal waits (retried) while the
  processes there are stopping.
- **Views.** A thread's right panel lists its processes under its files (a bot's thread, which has
  no files, lists them under its Upcoming in the column beside it; its scripts' runs only while they
  run), following the entities: those that run, and those that failed since the app started
  (`processes::listed`, `Process::failed`). A row is a dot
  for where it stands, its name, and its address (which opens in the browser) or how long it has run
  ([`ui::processes`](../src/ui/processes.rs)). A row opens its page (`PageStep::Process`), a
  terminal attached to it (see Terminals): the log file read as it grows (the last 2 MB at first,
  20,000 lines of scrollback) at the view's size, which becomes its PTY's, with Stop or Restart,
  copy and search (Ctrl+F). Its first line is the command, which only the view has (`Terminal::start_with`): it's in
  no log and no copy of the output, and stays first when the scrollback drops its oldest lines. What's typed there goes to its PTY (`ar_pty::run::write`), so Ctrl+C
  interrupts it. Log lines stay in files, never in the database.
- **The turn's commands.** Over its processes, the panel also lists the commands the thread's turn is running
  and waits on (Hub's `bash`, Claude Code's `Bash`, Codex's commands), marked "agent". They come from the
  transcript (`Transcript::running_commands`: the running turn's calls of kind `Run`), are kept in memory only, and
  go with the call or the turn. One is listed once it has run for 2 seconds, so quick ones don't flash by. Their
  output is in the conversation, so they have no log, and no Stop: the chat's ends the whole turn, as an agent has no way to end one
  command. A bot's own commands are processes
  already (`Process::is_call`), so its column lists only those. What Claude Code leaves running after a turn
  isn't listed.

### Running a repo's app

The user runs the repo's app from the App tab of a chat's right panel, and of the work panel on a pull request's page and
a ticket's ([`ui::app_panel`](../src/ui/app_panel.rs)). A chat has it when it's of a repo: not with no repo, not in a
bot's own thread, and not before it has its worktree. What a tab shows, and where its app runs, is one live query
([`ar_tasks::code::state`](../crates/ar-tasks/src/code.rs)).

- **What it is.** A process (above) with `app` set (`processes::AppRun`): the folder it belongs to (a checkout or a
  worktree), its repo, the command to run first there and the processes it waits for. It's the folder's rather than the
  chat's, so every chat there shows the same one (`apps::in_folder`), and the lists of processes leave out that of
  their own folder. It still stops with the chat that started it.
- **Commands** are in the database, in a `repo_app` a repo ([`ar_store::apps`](../crates/ar-store/src/apps.rs)): the
  user's own, the one last picked, what runs first in a new folder, and whether one runs at a time. Those found in the
  repo's files ([`ar_repo::start`](../crates/ar-repo/src/start.rs)) are read off the UI thread while the tab is on
  screen, and only offered. Only the operator may apply these actions: no agent or bot says what runs.
- **One after the other.** `AppAction::Run` makes a new process and stops the folder's one that runs, and with one at a
  time those of the repo's other folders. The new one's `after` names those still ending, and its start is queued with the
  end of the last, so its ports are free. A restart is the same with the same command.
- **Ports.** An `app_folder` a folder has the first of its ten ports, picked by the connector at the first start
  there: ten that no other folder has and nothing listens on, between 21000 and 30999 (under those the systems give out
  themselves), from a place that differs between data folders. `PORT` is the first. They're free again once the folder
  is gone.
- **First in a new folder.** With `first` set and not yet done in the folder (`AppFolder::ready`), the connector runs that
  instead; when it goes well, `SetUp` queues the app as the next run of the same process, else the process has ended.
  A folder made again at the same path (its creation time differs) is new.
- **Stopping all of it.** Everything an app starts has `AGENT_HUB_APP` in its environment, the path of its log. When it
  ends, before that's recorded, what still has it is ended (`supervisor::end_marked`), also in a session of its own;
  so it is as the app quits, and at the next start after a crash. What clears its environment, or isn't its child, such as
  a container left by `docker compose up -d`, isn't reached. Windows ends the process tree.
- **Where a pull request runs.** In the folder of the agent that did its work, while git last saw its branch there. Else
  in a folder made for it, a worktree on no branch among the app's data (`apps::copy_folder`, `apps/shop-r12`), so
  neither the user's checkout nor a tool that looks in the folders above it is in the way. The run says which commit
  (`AppRun::copy`), and the processes connector has the folder at that commit first (`worktree::check_out`); with other code
  there, what runs first runs again. Files changed there that are in the way stop it. Its commands are read from
  the commit by the git connector (`PullRequestGit::starts`), as the folder may not be there. Its app is no thread's.
- **Whose code it is** (`code::whose`) comes from its source. A GitHub pull request someone else opened is theirs,
  whatever its commits say, also where its commit is checked out in a chat's or a ticket's folder. Otherwise it's
  whoever wrote or committed what the repo's main branch doesn't have yet, whatever branch it merges into
  (`ar_repo::makers`, which the git connector keeps with a folder's state and a pull request's), by their addresses: the
  repo's `user.email`, those of the operator, and those of their GitHub account. It's unclear, and asked about, with over
  1000 commits, or when the user's own pull request has its commits in someone else's repository or one GitHub doesn't name.
  A commit's author can be made up, so an address alone is trusted only in work that isn't someone else's pull request: a
  person who may push to the user's branch and signs as them isn't told apart.
- **Someone else's code asks first.** The user's word is an `agreed_code` row for one commit, written with the run
  (`RunApp`), by the operator alone. The view asks, and the connector decides: before it checks anything out or runs
  anything, the first command included, it reads who made the commit that's there now and refuses one that isn't
  theirs or agreed to (`code::check`). That holds for a chat's folder too, which has the same app. The checkout runs
  with hooks and the file system monitor off, since `core.hooksPath` may point into the checked out files.
- **Its folder goes** once the pull request is merged, closed or gone. A `work_copy` row says it's there, written before the
  folder is made. The `worktrees` connector looks as pull requests and processes change (`code::over`): it stops what
  runs there, and once that has ended removes the folder. Uncommitted or untracked files, or commits made there, keep it,
  and it's looked at again once a day and at the next start.
- **Its log** starts with each command it ran (`Spec::heading`). A view there before the process starts gives its
  terminal its size (`ar_pty::run::resize`).
- **Its address** opens through `browser::open_address`, as every process's does.

## Terminals

The user opens shells in the app: with Ctrl+` (the `toggle_terminal` shortcut, in the folder or
worktree of the thread on screen, else the repo open in Repos, else the open repo), or with a
right panel's terminal button (in that panel's folder). Each is a tab of the panel below the main
area ([`ui::terminal`](../src/ui/terminal/mod.rs)); a process (above) opens in the same view.

- **Sessions** ([`ar_pty::session`](../crates/ar-pty/src/session.rs)) run the user's shell
  (`$SHELL`, `%COMSPEC%`) in a PTY of their own, leading a session and process group, with
  `TERM=xterm-256color` and `COLORTERM=truecolor`. They're UI state only: no entity, no log, nothing
  kept across restarts. Closing a tab (or the shell exiting, which closes it) drops the session,
  which sends SIGHUP to its group; as the app quits, every shell is hung up
  (`session::hang_up_all`).
- **The screen** ([`ar_pty::terminal`](../crates/ar-pty/src/terminal.rs)) is `alacritty_terminal`'s
  parser and grid (Apache-2.0): ANSI and 256/true colours, the alternate screen, a scrollback
  (10,000 lines for a shell), selection, literal search and the answers to the program's questions
  (written back to it, but not for a process's log replayed from before the view attached).
- **The view** ([`ui::terminal::view`](../src/ui/terminal/view.rs)) draws the cells in a canvas as
  Zed's terminal does: a rectangle per run of one background, the text in runs of one style shaped
  to the cell width (`force_width`), then the cursor, in the theme's colours and monospace font.
  It fits the terminal to its size. Keys go through `ar_pty::keys` (xterm's encoding); the app's
  shortcuts a program reads (Escape, Ctrl+letter, Alt+key) are bound to `NoAction` in the
  `Terminal` key context so they reach it, all but Ctrl+`. The mouse selects (double click a word,
  triple a line), the wheel scrolls the scrollback (or sends arrows on the alternate screen),
  Ctrl+Shift+C and Ctrl+Shift+V copy and paste (bracketed when the program asks). Its visible
  lines are labels for screen readers and the UI checks.

## Pull requests

A pull request, local or on GitHub (told apart by its host), is an entity of its own, never a
task; storage still calls them reviews. It's a `PullRequest` (kind `review`, numbered
from the `review_counter` entity and shown as `PR-1`, `PR-2`…; see Ticket and pull request keys
below) in
[`ar_tasks::pull_request`](../crates/ar-tasks/src/pull_request.rs). It's on the ticket whose work it
holds (`PullRequestOn::Ticket`), or, for work on no ticket, on the thread that asked for it
(`PullRequestOn::Thread`). It keeps its `reviewers`, whom it waits on (see Reviewers and answers below), the thread that asked
(which hears the answers), whether it is open or closed and its `ReviewRequest`
(snapshot, threads, timeline, answer). It never shows on the board or in the task list.

A ticket has one open pull request at a time, and it drives the ticket: `Op::RequestReview` moves
the ticket to In review, an answer requesting changes moves it back to In development, and its
work landing on the base branch makes it Done. A request while the ticket's pull request is open (or
approved and not merged yet) updates it in place: same id, the new summary and
comparison snapshot, and it waits on its reviewer again. A ticket whose pull request is over gets a
new one; the ticket's properties start with the current one and fold the ones before under
"Earlier pull requests". Cancelling a ticket closes its open local pull request; deleting it hides its
pull requests, which come back with it or go when it's deleted forever. Every role sees every
pull request, as it does every ticket.

- **State.** Both hosts distinguish draft, open, merged and closed. An open pull request can
  show Review requested, Changes requested or Approved. A local approval keeps a pull request
  with a branch to merge open and asks its agent to merge once; requesting changes withdraws
  that approval and waits on the author. A branchless request can end with an answer alone.
  GitHub supplies its own review decision; approval there never asks an agent to merge.
  Work on GitHub is merged by the operator on GitHub or with the app’s Merge button.
- **Comments.** A comment on the pull request's conversation is a
  `PullRequestChange::Comment` in its timeline: posted at once, by the operator from the Overview's
  comment box or by anyone with `pull_request_comment` naming no thread or file, on an open pull request or
  one that's over (not a cancelled one). It isn't a thread: nothing replies in it or resolves it,
  and it's answered with another comment. It reaches the pull request's author (the thread that asked,
  as a message, as answers do), its reviewers, and its ticket's assignee, watchers and the
  threads watching it, never whoever wrote it; the operator finds it in their
  [inbox](#the-inbox). The data migration `2026_12_09_general_comments_as_comments` made the threads on
  the pull request as a whole that were such comments (started by `review_comment`, or by an Overview
  comment sent as an answer without a verdict that carried nothing else) comments, one for each
  thing said in them.
- **Host and ticket.** `PullRequest::host()` chooses the host's behavior. The properties pane
  shows Local or GitHub, and an unlinked pull request on either host can be linked to a ticket
  here. A local pull request linked from a thread still updates in place when that thread asks
  for another review without naming a ticket.
- **The work panel.** Where a pull request stands, the one thing to do next and what's in the "…" menu are one pure
  function, [`ar_tasks::work::work`](../crates/ar-tasks/src/work.rs), over a `Seen` made of what's stored (the pull
  request, what the git and checks connectors read, what waits to go to GitHub, the comments not sent, and its agent).
  It's worked out each time and stored nowhere. The first state that fits wins: merged, closed, merging, merge failed,
  comments not sent, draft, conflict, checks failed, changes requested, checks running, behind, waiting on others, ready.
  Whose code it is picks the word: a local pull request, and one on GitHub from the operator's account, has Merge;
  someone else's has Approve. `PullRequests::work` reads it for any view, and `WorkPanel`
  ([`src/ui/work_panel.rs`](../src/ui/work_panel.rs)) shows it. **Merge** on a local one is the operator's approval
  (`Verdict::Approved`), held to what approving is, which has its agent merge it; on GitHub it queues `pr.merge`.
  **Fix**, **Update** and **Retry** send a message (`work::message`) to the thread that did the work, or was asked to
  merge it (`PullRequestEvent::Ask`), so they aren't there without one. The merge of a local one counts as failed once
  that agent's turn ended after it was asked with nothing waiting for it and no claim in; a bot's turn says that only
  when it failed, as it hands work on. Close closes it here (`Verdict::Closed`) or on GitHub (`pr.close`).
- **The files of a pull request** are the panel's Changes on its page. The page makes the list
  (`PullRequestScreen::list_files`: the files of the diff shown, each with its `Reading`: viewed, changed since, open
  comments) and hands it over as it draws (`WorkPanel::set_files`); a row picked goes back to `PullRequestScreen::select`.
  It's the list chats and tickets have ([`src/ui/change_list.rs`](../src/ui/change_list.rs)). `WorkPanel::follow_page`
  shows it as the page goes to Files and gives the Overview its tab back.
- **The work panel in a chat** is the same view (`WorkPanel::in_chat`), whose bar and checks the files panel
  ([`src/ui/files.rs`](../src/ui/files.rs)) shows with its own tabs. Its pull request is worked out from the thread, its
  folder's branch and what's there (`work::pull_request_of`), and stored nowhere: the one the thread asked for or did
  the work of, else the one of the branch checked out, an open one first. One that's over counts until something is
  changed or committed after it, and the thread's own doesn't while the folder has work on another branch. Someone else's
  on GitHub is matched by its commit too, as a fork's branch may have the same name. `Work::off_page` puts Review in place
  of what approves or merges. With none, `work::branch` offers Create PR, a message to the chat's agent
  (`work::create_message`, delivered by `PullRequestEvent::AskForOne`); not in a bot's thread, before the first message or once the chat is done. What Fix and
  Update ask goes to the agent that did the work, or to the chat's where nothing says whose it is.
- **The work panel on a ticket** is the same view again (`WorkPanel::on_ticket`), whose Details tab is what the ticket's
  page draws ([`src/ui/task_detail.rs`](../src/ui/task_detail.rs)). What the ticket's work is comes from
  `work::of_ticket`: its latest pull request, or the branch in the folder its executing thread works in while the ticket
  is open and something is there. One that's over gives way to what's committed or changed after it. As agents may share
  a checkout, a folder counts only as a worktree or on a branch of its own, and a branch that another ticket's pull
  request has is that one's; an unlinked pull request of the branch is this ticket's. Without work the page shows its
  properties alone. The page says all this to the panel each time it draws (`WorkPanel::follow_ticket`), and holds the
  folder, looked for again when the thread moves. Changes lists what the git connector read of the pull request, else
  the folder's `Changes::work_files`, with the chat's list ([`src/ui/change_list.rs`](../src/ui/change_list.rs)). Create PR
  isn't there where the thread works for a bot, which opens them itself.
- **What a chat's Changes lists** is `Changes::work_files` ([`ar_repo::files`](../crates/ar-repo/src/files.rs)): the
  working tree against where the branch left its base, read by the git connector with what isn't committed. The diffs are
  kept with it up to 20,000 changed lines; past that a file opens whole. Agents and Repos still get only what isn't
  committed (`Changes::files`).
- **Publishing to GitHub** ([`hosted::publish`](../crates/ar-tasks/src/hosted/publish.rs)). The operator alone makes a
  local pull request one on GitHub (`PublishAction::Start`, with the head and the threads they were shown). It goes out
  as two effects, each queued by the acknowledgement of the one before: `branch.push`, sent by a connector that does
  nothing else (`git_push`, [`ar_repo::push`](../crates/ar-repo/src/push.rs)), then `pr.create`. Until GitHub has
  answered, the pull request is a local one like any other, and a refusal leaves it so: that it's being published is
  only the unsent effect. The push is the only one the app makes. It takes the commit confirmed to that one branch of
  `origin`, never by force, with no tags or hooks, and is refused when `origin` isn't the connected repository alone,
  when the target isn't there, or when the work sits on commits of the target that aren't. The answer makes it the
  hosted one in one write (`become_hosted`): the same id, so `PR-12` still names it, with `remote` set. In that write
  everything said on it is marked private but the operator's own words in their open threads on files, as far as they
  were said when they confirmed; those go as one review, on their lines where GitHub's diff shows them, else on the
  file, and their later comments in them as replies. The author's thread hears of it in its next turn. A pull that sees
  the pull request before the answer is written knows it by the marker in its description, and does the same.
  Commits made later aren't pushed.
- **Reviewers.** The list keeps each reviewer and their latest answer to the current request.
  A fresh request clears the answers locally; a quiet rebase does not. Only reviewers with
  no answer are waiting, except that requested changes send the pull request back to its author.
  For GitHub, requested reviewers and reviewers who submitted an answer both come from the pull.
  Adding a person queues `pr.request_reviewer`, which adds to GitHub's current requests; adding
  a bot stays here, including when a later pull refreshes the other reviewers.
- **Answers.** The thread that asked hears an answer with what to do next. The ticket's bot
  assignee and its watching bots and threads hear who answered, which pull request and ticket, and the
  verdict, never whoever answered; a bot that asked hears it only in its thread. The operator gets
  no notification for this.
- **Editing.** As on GitHub, the title and summary are rewritten (`Op::EditReview`, the
  `pull_request_update` tool, a field on the pull request screen) by its author (its `created_by`
  or requesting thread, so the bot that opened it), the operator and the app; the timeline
  records `PullRequestChange::Edited`, with no diff. `pull_request_open` never touches the summary. A
  posted comment, a thread's reply or an answer's note is rewritten or deleted
  (`Op::EditReviewComment`, `pull_request_comment` with `comment`, the pencil and bin on the card) only
  by whoever wrote it. Comments carry no id: `ar_tasks::pull_request_edit::CommentRef` names one by
  where it is (`t3.1`, thread 3's second comment; `c<unix second>` a conversation comment;
  `a<unix second>` an answer's note), which `pull_request_get` prints. Comments are only appended and
  a deleted one stays as a tombstone (`deleted`, no text), so on a local pull request the names never move. On
  GitHub's, a pull can put a comment written there before one that's only here, so rewriting a private comment is
  wrapped in `Op::Private`, which is refused once a public one is at that name; deleting a
  thread's only comment removes the thread, as on GitHub. An edited one has `edited`.
  On a pull request from GitHub the operator's edits go out through `hosted::github_edits`
  (`pr.edit` for the title and summary, `pr.comment.edit` and `pr.comment.delete`, as field
  edits: a pull keeps what was written here until it's sent, and a change over there wins
  otherwise); a bot's or agent's go only as `for_operator`, and the title and summary of a
  teammate's pull request are the operator's alone. A comment still on its way to GitHub can't be
  rewritten until it's there, and one that never goes (a bot's) is rewritten here alone.
- **Threads.** Comments on code are `CommentThread`s, numbered per pull request from 1, on a line or a
  range of lines of a file, or on a file, each with the lines it was written on. A round's
  general comments are threads on the whole pull request. Its summary appears on the timeline.
  Draft comments (`review_draft`) become threads or replies when the round is submitted.
  Either side replies and resolves (`Op::ReviewComment`: the thread cards
  of the pull request screen, the `pull_request_comment` tool); a reply to a resolved thread reopens it,
  which is the only way to reopen one (a private reply leaves a thread on GitHub as it is). A pull request that's over takes no more of these from agents,
  but the operator can still post in its threads and on its lines (a box kept through the
  answer). An update marks a thread
  `outdated` when its lines no longer read as they did (`RequestReview::texts` has the files as
  they are now); it stays, folded, with the code it was written on. Resolved threads fold too.
- **Timeline.** What happens is a `PullRequestEvent` in `timeline`: asked, asked again after an
  update (with the files that changed since), comments, every answer, threads started,
  resolved and reopened by a reply, merged, cancelled. As on GitHub, pushing commits is
  apart from saying something: what an update's `pull_request_open` says is a comment of its own
  by its author right after the event (the data migration
  `2026_12_09_update_summaries_as_comments` split the updates that kept it inside them). The
  Overview tab of the pull request screen is one stream in order of time, as GitHub's
  conversation: the commits of the snapshot (with their authors, kept when it's taken; faces
  from the profile connector) as rows pushed together, events as small rows on its line,
  comments and answers with a message as cards, and the threads an answer started under it,
  those on files as compact cards that open them in Files, with the comment box at the end. A
  commit's subject opens what it changed alone in Files. The Files tab shows the diff with the
  threads under their lines.
- **Open boxes.** A line comment, reply or edit box never stops an answer: it goes without what
  the box holds, and a box with unsent text keeps the screen open (`PullRequestScreen::keep_unsent`).
  A click outside a box closes it when it holds nothing unsent, after the click has done its own
  job (`close_unused`), and opening another box goes back to one with unsent text instead of
  replacing it. Ctrl+Enter sends the focused box, and otherwise answers.
- **What it shows.** An open pull request compares the current head of the author's branch
  with its merge-base against the local branch its approval squashes into, as on GitHub. One function gives that branch
  (`Repo::review_base_branch`), for the
  comparison, the merge check and the landing check alike. The author gives `target` in the
  first `pull_request_open`, either a local branch or a remote-tracking name such as `origin/main`
  that resolves to local `main`. Updates can omit `target` and keep the original local branch. A
  local branch strictly behind its remote-tracking branch is still what it compares with; the header says so
  ("main is 3 commits behind origin/main", `Repo::behind`), and the app never moves it. Its
  remote-tracking branch does move, with a fetch in Repos or for the merge gate, and open pull requests
  follow that as they do after a fetch in a terminal. The header shows where the work lands as two branch chips, `main ← work`, each
  copying its name. The comparison uses local Git refs and committed
  content. The pull request screen follows those refs as they move. Each request records the target
  tip, merge base and head commit IDs in its timeline event, with the time of the request.
  The Overview shows its short head ID and `pull_request_get` lists the full record. Older requests
  with no recorded version have no IDs on their events. The latest `PullRequestSnapshot` keeps file
  blob IDs and commits for the timeline and comment anchors. The app keeps that snapshot's head
  alive at `refs/agent-hub/reviews/<id>/head`. Viewed marks are by blob ID.
- **Git, through the connector.** The pull request screen, the ticket's row, hover cards and
  the board read pull requests from the local store only, and no view or tool of theirs or of tasks
  runs git: the `git` connector is the only caller
  ([`ar_tasks::pull_request_git`](../crates/ar-tasks/src/pull_request_git.rs), run from
  [`src/connectors.rs`](../src/connectors.rs)). What pull requests need of git is a `review_git`
  entity per pull request in hub.db: the head and base refs with their commits, the range shown
  (the pinned merge-base and the head), how far the base is behind its remote, the changed files
  with their stats and blob IDs, the commits, where the threads on lines are now when the branch
  moved since the request, whether merging it would conflict (with the files), the commit that landed the work, and the last error. Big content
  stays out of hub.db: diffs and blobs are fetched through the connector on demand, read-only,
  and cached by commit or blob ID under the cache folder
  ([`ar_store::git_content`](../crates/ar-store/src/git_content.rs): a view applies
  `GitContentAction::Ask`, a `git_content_request`, and reads the cache when the request is
  gone; kept 30 days). The connector reads a pull request when asked (`PullRequestGitAction::Ask`, a
  `review_git_request`: on `pull_request_open`, and when the pull request screen opens), with a folder
  whose repository changed (the watcher sees refs move in the main checkout and linked
  worktrees alike), and every minute for every open or approved, unmerged pull request, writing
  only what changed. While a pull request is on screen (`connectors::OnScreen`), the connector
  also compares its branches' tips every 2 seconds, for moves no watcher sees (a repository
  not open, or no inotify instances left); that writes nothing unless one moved. The first such pass fills the data of pull requests from before. While a
  request waits, the screen shows "Updating…" over what it read last, never an empty screen.
  `pull_request_open` records the request (with the folder and target to pin, `PinAsk`; with `repo` and
  `branch` the folder is the repo and the head is that branch's ref, whatever is checked out, kept in
  `PinState::branch` so updates keep it) and
  answers at once with the pull request's id, saying the diff is being pinned; the connector pins
  it (`PullRequestGitAction::Pinned`, which applies `Op::ReviewPinned`: the snapshot, the request's
  version, the threads started before the request followed to it, the files the update
  changed), or tells the agent why it couldn't (`PinFailed`, which applies `Op::ReviewPinFailed`
  and sends a message to its thread). An update that names no branch first looks at the
  pull request's own (`pull_request_git::moved`: the pinned branch's ref against the snapshot, never a
  folder's checkout): with new commits there, that branch is what's pinned (`PinAsk::moved`), and
  the same changes on a newer base are a plain rebase, which keeps its answers. Otherwise
  the pull request follows the branch checked out in the folder. A new pull request that names no target is refused with the
  repository's local branches, as the folder's last read lists them (`GitState::branches`).
  Each request that asks for a pin is numbered (`ReviewRequest::pin`, a `PinState`, and
  `PinAsk::ask`): a result applies only to the request it was asked for, so a stale one (the
  agent asked again meanwhile) is dropped and the newest fills its own timeline event. Until the
  pin of the last request lands the pull request is unpinned: it can't be approved or merged, from the
  screen, a card or a tool (the rules refuse `Verdict::Approved`, `Verdict::Merge` and
  `Op::ReviewMerged` with a message saying so, and the work panel has
  Merge disabled, which says so). Its merge can't be reported either: `report_merge` and
  `report_work_merge` (for its ticket) refuse at once, saying why
  (`ReviewRequest::unpinned_merge_reason`, `Tasks::work_merge_refusal`); a claim recorded
  before its author asked again waits to be checked against the branches pinned then. A failed
  pin keeps it unpinned, showing why, until its author asks again, with the target it names
  then (or the one asked for before); a claim waiting on it is rejected with that reason.
- **Merging.** The git connector checks the live target and head commits with
  [`git merge-tree --write-tree`](https://git-scm.com/docs/git-merge-tree), using a temporary
  object store, as it reads the pull request (`PullRequestGit::conflicts`). When either tip moves it checks again. The work panel says which files conflict,
  has Fix, which asks the agent to resolve them, and offers no merge while conflicts remain.
  Approving work on a branch of its own doesn't finish the ticket yet: the answer
  the agent gets (`sync::merge_instructions`) tells it to squash-merge the branch into its base
  as one commit (no merge commit, no push) and to report the commit with `pull_request_review`
  (`verdict: "merged"`). The app records the claim (`report_merge` in
  [`src/ui/pull_request/mod.rs`](../src/ui/pull_request/mod.rs): a `merge_claim`); the git connector
  checks that the commit is on the target and matches a squash of the pinned head branch
  (`pull_request_git::check`) and writes what it found, and the app, following that data, settles the
  claim (`pull_request_git::SettleClaim`), which applies `Op::ReviewMerged` in the same write: the
  pull request is over, the ticket done, and the timeline says "Merged as <short id>: <subject>". A
  claim checked while the app was closed is settled when it starts. Each claim has an id of its
  own, so a corrected claim about the same work is checked and answered apart. When Agent Hub saw the merge on the base branch first and closed it itself, the agent's word is still claimed and checked against the pinned branches, and a claim of the same commit settles as gone through. The tool call
  waits for that check without holding the UI (its answer is parked by claim id,
  `WorkspaceView::merge_answers`) and answers with the outcome; past 8
  seconds (the tool server waits 10) it says the check goes on, and a claim that doesn't hold
  then reaches the agent as a message. When the branch doesn't apply, the agent doesn't merge: it rebases,
  commits and calls `pull_request_open` again, which voids the approval, so the reviewer sees the
  resolution first. "Merge anyway" on the pull request screen (`Verdict::Merge`, after
  `Op::OverrideGate`) asks for the same past the merge gate. A ticket has no Merge of its own: when the user tells its agent to skip the
  review, the agent merges where they say and finishes the ticket with `task_complete` (an outcome, or the
  squash commit of its worktree branch, claimed and verified the same way, `report_work_merge`). When the thread that asked is gone, the app starts one in the
  repo for the ticket's agent to do the merge.
- **Following the branch.** Each read of a pull request by the git connector checks whether its
  head is in its target branch, or a commit with the same change is (`pinned::branch_landed`,
  by ancestry or patch ID), and stores that commit (`landed`). The app follows the
  `review_git` data (`follow_review_git`, no poll of its own): one whose work landed
  closes as merged with that commit, whoever merged it.
- **Reviewers and answers.** A pull request waits on its `reviewers` (`Reviewer`: a party, who
  added them and their note). The first comes from where the work came from, never from its
  author (`Run::first_reviewer`): the assignee of the ticket it's on; for one on a
  thread, whoever started the thread (its first participant: the operator for their chats, a
  bot for its threads). A pull request whose author would be its own first reviewer (a bot asking
  about its own ticket) waits on the operator. An agent working a bot's ticket has no
  `pull_request_open` (`Tasks::works_for_bot`; its session has the `worker` tool role, and the
  core refuses the call): it finishes with `task_complete`, and the bot opens the pull request for
  the ticket's work with `pull_request_open` and `ticket`, so the bot is the requester and hears
  the operator's answers and comments through the usual routing. Whoever asks again becomes
  the requester. `pull_request_open` has no reviewer to
  pick. Anyone but the author (`PullRequest::is_author`: who asked, or the agent of the thread
  that asked or works on its ticket) adds reviewers while it's open (`Op::AddReviewer`: the
  `pull_request_add_reviewer` tool, and Add reviewer on the pull request screen's Overview); it then waits
  on them too, the timeline says so, an added bot hears it with the note, and an added
  operator finds it in To review, Waiting on me and `pull_request_list`'s `pending_for_operator`. Reviewers
  only say whom a review waits on and who hears of it: any bot can comment, request changes
  or approve any pull request. A conversation
  agent records an answer the user gave in that conversation with `pull_request_review` (`approve`,
  `request_changes`, `close`), quoting the user's words in `note`. The timeline says
  "Approved by you in chat (recorded by <agent>)".
- **Pending reviews.** A comment on a line, range or file always joins the pending round, as
  do replies in existing threads. While there's one, the work panel's button is **Send back**, which sends the
  round at once with no dialog, as a request for changes; as comments when all of it is private, or on the operator's
  own pull request on GitHub, where nobody requests changes of themselves. A comment in the Overview box posts immediately as a plain conversation comment.
  The `Commented` verdict and a draft's summary and overall text stay in the data layer for
  agents and old drafts; the UI doesn't offer them. Drafts are local and survive a restart.
- **Who hears what.** A submitted round goes to the author in one turn, with the verdict,
  summary and comments by thread number, file and line. The action records the review and
  queues the delivery in the same transaction. The review delivery connector acknowledges
  the outbox effect as it writes the local inbox item. The runner moves the inbox item into
  its durable queue or notice batch before sending. Reviewer tool comments reach the
  author after 20 quiet seconds, with a two-minute cap. A bot hears when a pull request is ready
  or updated, and hears the note when added. Conversation comments also reach the pull request's
  other participants and watchers. Author replies still reach reviewers. Whoever asked the operator something
  hears the reply, and a bot hears what mentions it (`spoken_to`), whoever's the pull request is. What the operator hears of
  any of it is in their [inbox](#the-inbox).

Pull requests were tasks (a subtask of kind `review`, and before that one follow-up task a round).
The data migration `2026_12_08_reviews_as_their_own_entities` makes each of them, or each
follow-up chain, one `review` entity, numbered in order of creation, with the task ids it had as
`aliases`: "Review t71" in a chat, a link, `pull_request_get t71` and the ticket's history still name
it (`PullRequestRef`), and `task_get t71` points to it. Their comments become threads (resolved where
a later round no longer carried them, outdated otherwise) and their answers timeline events; a
ticket keeps its newest open review open and the others are cancelled; drafts and history
causes are re-keyed to the new ids, and the review tasks are removed, freeing their ids in the
task list. The data migration `2026_12_08_reviews_as_branch_pairs` gives unsnapshotted reviews the requester's head
branch, the default target and an initial committed comparison. A head already on its
target has an empty compare. `2026_12_09_reviews_merge_into_local_branches` turns a stored
remote-tracking base (`origin/main`, the default before) into the local branch it merges into.


### Repo checks

A repo can say what a pull request's work must pass before it merges, as a repo on GitHub does with
its workflows and branch protection. The checks file is `.agent-hub/checks.json`, committed in
the repo ([`ar_repo::checks`](../crates/ar-repo/src/checks.rs), which holds the types, the
validation, the path filters and the JSON Schema that `repo_checks_get` answers with):

```json
{
  "version": 1,
  "gate": { "fetch_base": true, "require_rebased": true },
  "checks": [
    { "name": "rust tests", "command": "cargo test --workspace",
      "paths": ["crates/**", "src/**", "Cargo.*"], "timeout_minutes": 30 },
    { "name": "docs", "command": "make docs-check", "paths": ["docs/**", "!docs/drafts/**"],
      "dir": ".", "env": { "LANG": "C" }, "required": false }
  ]
}
```

A check's `name` is unique (at most 60 characters) and its `command` runs through the shell
(`sh -c`, as a process does) and passes on exit 0. `paths` are globs (`**` crosses folders, `*`
and `?` don't cross a `/`, a leading `!` excludes): with none the check always runs, with some it
runs only when the pull request changes a file that one matches and without a match it is *skipped*,
as a workflow's path filters skip it. `dir` is relative to the repo's top (no `..`, nothing
absolute), `env` is a map of strings (the file is committed: no secrets), `timeout_minutes` is
1 to 240 (default 15) and `required` (default true) is whether a merge waits for it. `gate`
(both default true) is whether a merge waits for the base to have been fetched just now and for
the branch to be rebased on it. Unknown fields and other versions are errors, and every problem
in a file is reported with its place (`checks[2].dir: …`).

**The file is read from the base branch's newest tip, never from the branch under review**, so a
branch can't weaken its own gate: a change to the file is enforced once it lands (a repo's first
checks file therefore needs one ungated merge). A repo with no file at its base has no gate at
all; an invalid one stops every merge, with its problems as the reason, until it's fixed.

**Runs** (`ar_tasks::pull_request_checks`): the `checks` connector (`src/checks.rs`) follows each local
pull request the git connector follows that has a branch of its own and a pinned head. For each it
reads the file at the target's tip, fetches the base's remote (`git fetch <remote> <branch>`,
leaving `FETCH_HEAD` alone, which says when every branch was fetched) when the file asks and the last fetch is over a minute old (without a remote
the base is as fresh as it gets), counts the commits of the base's newest tip the head lacks, and
records a `repo_checks` entity (the file or its problems, `fetched_at`, `fetch_error`, `behind`)
and a `check_run` per check **for that head**: `queued`, or `skipped` when its paths match none
of the pull request's changed files. A run's id is `<review>:<head>:<name>`, so a new head (the author
asked again) has runs of its own and those of the old head go; a run's result is never read for
another head. The queued runs run **one at a time per repository**: the head's files are
exported into a plain copy (`git read-tree` and `checkout-index` with a temporary index, no
`.git`, removed with the pull request's last live run) and the command runs in it as a process
(`ar_pty::run`, the output in `processes/check-<review>-<head>-<n>.log`, kept and pruned like a
process's log) with `CI=true`, `AGENT_HUB_CHECK=<name>` and the check's `env`. A run is
recorded as running before it starts, so one that ends at once isn't recorded over; one past its
timeout is stopped and recorded `timed_out`; one that a signal ended is `cancelled`; a run a
previous run of the app left running is queued again. *Run again* (`ChecksAction::Rerun`, the
app or the operator) queues a finished run again with the attempt counted, and a result of an
earlier attempt is dropped. A run has a `source`: `local`, or `github` for the status checks of
a pull request, whose connector writes into the same list.

**The merge gate** ([`ar_tasks::pull_request_checks::gate`](../crates/ar-tasks/src/pull_request_checks.rs)):
one pure function, used by the data layer's task action for every route that approves or merges
(the Merge, Merge anyway and Approve buttons, `pull_request_review` with `approve`, an agent recording the operator's
approval), and told which of the two it's asked for (`Gate`). Both are refused with
`The merge gate refuses pull request PR-n: <reasons>…` unless the checks were read for the pull request's
current head and each required check passed (or was skipped) on that head; a check still queued or
running is "waiting for check x". **Merging** (`Op::Answer` with any merging verdict but
`Approved`, and a merge of a pull request nobody answered) also waits for the base to have been fetched
in the last two minutes (and without error) and for the head not to be behind the base's tip.
**Approving** leaves those two out: the approval's message to the author says the branch is behind
(`pull_request_checks::behind`), the author rebases before merging, and a rebase that changes nothing
keeps the approval, so that merge is no breach. A hosted pull request merges on its host and isn't
gated here. **Merge anyway** is the operator's alone (`Op::OverrideGate`, refused in code to
anyone else): it records the reasons on the timeline (`PullRequestChange::GateOverridden`) and lets
that head through, and a new head needs a new override. The app can't stop an agent merging with
git by hand, so a merge found on the base branch (an agent's `merged` report or the app seeing
it) of a pull request that was never approved through the gate stands but is recorded as
`PullRequestChange::MergedWithoutGate` with the reasons.

**GitHub's status checks** come in with the pull request's own read (`pull.graphql`, one
`statusCheckRollup { contexts(first: 100) }` on the head commit: no extra request, so no extra
polling beyond the sync's pacer). `StoreReviews` stores each check run or status as a
`CheckRun { source: github }` of the head it was read for (`HostedPullRequest.checks_head` says which
head; runs of another head or no longer listed go; local runs are never touched), so the
Checks tab lists them after the repo's own, each row opening its run. A token that can't read
checks still reads the pull request, with none. The **hosted gate**
(`pull_request_checks::hosted_gate`, used by `github_edits::land`) applies to **Merge** only, never to
approving or Close, as on GitHub: a required check still queued, running or not passed, a rollup
still `EXPECTED` (required checks that haven't reported), or more checks than were read while the
rollup isn't green, refuses the merge with its reason. Optional checks never stop it, and there's
no *Merge anyway* for a pull request: GitHub enforces its own rules.

The work panel's Checks tab shows each run's state, time and a log opened by clicking its row, with Run
again; what stops a merge is in the state's tooltip; the repo's
Settings has the gate switches, each check with its Required switch, and a form to add one,
editing the file in the repo's checkout; `repo_checks_get` and `repo_checks_set` read and write
it for agents in the checkout they work in (so it lands on their branch). Runs and their copies
of the work live in the app's data and cache, never in the repository.

## Sessions and message delivery

1. [`WorkspaceView`](../src/ui/workspace.rs) owns the running threads and subscribes
   to their events. A [`ThreadRunner`](../src/runner.rs) owns a thread's session,
   transcript, current workspace, permission policy and delivery queue.
   The chat view observes the runner. Task starts can create or load runners
   without opening a chat view.
2. The first message starts a session through the selected adapter. A saved session ID
   lets the adapter resume the conversation. The runner passes model and effort selections
   when the thread has them. Otherwise the agent uses its own defaults. The runner also
   supplies the MCP servers (see [MCP servers](#mcp-servers)) and the thread's scratch directory.
   For a new thread in a worktree the runner makes it first, whichever agent
   works there (`ready_own_folder`). It follows workspace changes, and the file viewer
   uses that folder.
3. [`Session`](../crates/ar-agents/src/lib.rs) handles process I/O, and its `Protocol`
   decodes the agent's output into neutral events. The runner applies them to the transcript and emits changes for
   chat rendering and persistence. Shared repo rules can auto-answer matching
   tool permissions. Questions and plan approval go back through the session as
   explicit prompt answers: for each question the options picked and an answer in the
   user's own words (`ar_agents::Answer`), which the transcript keeps on the tool call
   (`Tool::asked`) as the conversation's record of them.
4. [`Delivery`](../crates/ar-agents/src/delivery.rs) decides when to start a session
   and send the next message. The runner carries out those steps. User messages and
   app messages such as task starts or comments share the queue. During a turn,
   a message goes at the earliest point the agent can take it in, which its
   protocol says (`Protocol::steering`): Claude Code takes it in once its running
   tool calls end, which the answer to its `session/prompt` says, and gives it back on
   `$/cancel_request` until then; Codex takes it into the turn at once; other agents
   get it when the turn ends. The message joins the conversation when the agent takes it
   in (`Event::Steered`). Until then the user's messages join into one, which the
   user can take back to edit or remove; a message the agent keeps is asked back
   for that. A failed or stopped turn holds the queue until the user
   resumes it, sends a new message or retries. Waiting messages, and whether they're
   held, are saved with the thread (`Enqueue`, `Dequeue`, `Hold` and `Release` thread
   actions), and startup reloads threads with saved pending messages; held ones stay
   held until the user goes on.
5. [`ar_tasks::sync`](../crates/ar-tasks/src/sync.rs) interprets runner events for
   the task's executing thread. For example, a task moves into development when its
   agent starts working, and is marked idle when the agent stops without completing
   it. The app carries out effects from task changes, including stopping a turn,
   marking a thread done and queuing a task comment for its agent.

   A ticket's finished work goes to its assignee (see [Tickets' people](#tickets-people)):
   when its agent completes it, it's In review and waits on the assignee (in the
   operator's Waiting on me, or in the bot's notices, such as Hubie's for its worker
   tickets), and its watchers hear it. Work no agent does on someone's behalf is done
   once completed. That's routing, not approval or a permission: anyone (the operator, a
   bot or an agent) may set any status on any ticket, done included, as in Linear, so a
   bot finishes its worker's ticket once it has verified the work. A ticket's status is
   usually its owner's to move, though: its assignee's (the operator's when it has
   none), or the agent's working on it for them. Anyone may still move it when it makes
   sense, such as whoever answers a Blocked ticket's question moving it back. The bot
   prompt and the `task_update` and `task_complete` descriptions say so. Nothing moves a
   ticket on its own but the pull request integration and its own worker's lifecycle.
   That's guidance only; nothing refuses a move.
   There's no ticket approval, only the pull request review below. The operator answers an In review ticket in its comments: an operator
   comment on it is delivered to the executing thread (`Effect::AnswerComment`), waking
   it if idle, with a hint to answer with `task_comment`, or to do more and complete it
   again. The turn the comment starts counts as `ThreadEvent::Corresponding`, as a
   message from another thread does, so the ticket stays in review while its agent
   answers; the user's messages and other task messages (such as a review's answer)
   start one with `Running`, which moves it back into development.

The [session supervisor](../crates/ar-agents/src/supervisor.rs) tracks each agent
process. Shutdown closes agent input and then stops remaining process groups on Unix
or process trees on Windows. Crash recovery checks recorded PIDs against their
programs on Linux before reaping them.

On Linux with a systemd user session, agents give way to the user's apps
([`ar_agents::background`](../crates/ar-agents/src/background.rs)): a session's process, and the shells of the
commands, processes and checks the app runs, each start through `systemd-run --scope` in the user's
`background.slice`, and what they start stays there. That slice's CPU weight is 30 to `app.slice`'s 100, where the
app's window is. `systemd-run` becomes the program it starts, so process ids and groups, and with them all of the below,
are as without it. Terminals the user opens stay with the app, and so do the MCP servers it connects to: the
browser's starts the user's own Chrome when it's closed. (Chrome moves only its main process to `app.slice`, so one an
agent's command starts is held back; a page it opens in a running Chrome isn't.) Where a scope can't be made (tried once, at the start), commands start directly.

A process group doesn't hold everything an agent starts: Claude Code runs each shell command
in a session of its own. So the agent's descendants are looked up while it runs, before it's
asked to finish (`supervisor::started_by`; `/proc` on Linux, `ps` on macOS), and killed with
it, each only if it's still the same process (its start time), since an id can be reused
during the grace period. This covers quitting, a thread's session being closed or replaced,
and reaping an agent a crash left running. A process detached on purpose (its parent gone, as
a build daemon or `nohup … &` from a shell that ended) is no longer a descendant and stays.
So do the commands of an agent that ended by itself, including one that exits as a crash
closes its input: nothing tells them apart by then. Windows stops a running agent's tree.
Agent Hub's own agent is the exception: its commands are
[recorded](#agent-hubs-own-agent), so they end with it.

What a restart takes up: a thread mid-turn, and one whose turn had ended with work running in
the background (`ThreadMeta::background`, saved as the agent reports it; not set once the turn
was stopped or the thread paused or done). `ThreadAction::RecoverRunning`, at quit and at
start, marks both interrupted with `resume_on_start`, and the runner sends the agent the
restart message once. A thread whose agent is [no longer
offered](#when-a-threads-agent-is-no-longer-offered) is carried on with Hub instead, the handoff
standing for that message.

An agent shows tickets and pull requests as cards with the `show_cards` tool: the chat draws them from the call's input,
in place of a row for the call, bound to the tickets and pull requests they name when they're drawn. Hub writes them as a
fenced `agent-hub-cards` block in its message, as older conversations have them too. The format, and how its actions go
through the app's own operations, are in [Cards in messages](message-cards.md).

### Claude Code and Codex over ACP

A session of Claude Code or Codex is a process of `agent-hub-acp <claude|codex>`
([`adapters/`](../adapters/README.md)), which comes with the app and runs the installed program. `agents::launch` starts
it, and [`ar-acp`](../crates/ar-acp) speaks the Agent Client Protocol (version 2) with it. The older adapters
(`ar-claude`, `ar-codex`) still do the rest: whether the agent is ready, what it offers before a chat starts, its usage,
a chat's name, its files, and the edits in chats from before.

- **The program.** `CLAUDE_CODE_EXECUTABLE` or `CODEX_PATH` always names it. For a Codex from npm that's the native
  program in its package (`ar_acp::codex::native`), since the launcher needs Node. The app's Bun variables aren't passed.
  Claude's adapter would compact a long conversation by itself after an hour idle: that's off.
- **The folder.** The app makes a new thread's worktree. A thread from before starts in the folder it was last seen to
  work in, such as one Claude Code made, and its session goes on there.
- **Going back.** A checkpoint names the user's last message (`acp:<id>`), and Edit and Retry go back with
  `session/rewind`. One from before ACP, or one the agent can't go back to (`Event::NotRewound`, as to before a
  `/compact`), gives way to a fresh session told of the chat (`ThreadRunner::start_over`), which a line in it says.
- **One process a session.** Codex refuses a session another process has, so the next one waits until the last has ended
  (`ThreadRunner::let_end`).
- **Cards.** Claude Code's input comes a field at a time as the model writes it, so a call's event can come again with
  more, and its card changes in place. Codex's own review of a call has no card.
- **Refusing** a call ends Codex's turn, which counts as finished.
- **Titles.** Codex's adapter has a model title each new session that has no title of its own. The app doesn't use it, so
  the client titles the session with the first line of its first message, just ahead of that.
- **Not there:** Codex's subagents show no card, notices are only logged, and a planner's `read_only` isn't passed (no
  planner runs on them).

In the UI checks and the app's tests, `scripts/fake-claude.py` and `scripts/fake-codex.py` stand in for the programs,
behind the real `agent-hub-acp`. They answer as the real ones were recorded to, Claude Code to Anthropic's SDK and Codex
to its adapter. The app's tests therefore need `make adapters` first, which `make check` does.

### Agent Hub's own agent

`AgentKind::Hub` (stored as `hub`; its shown name comes only from `AgentKind::name`) is an agent the app brings along,
built on [pi](https://github.com/earendil-works/pi). It's always there. Bots run on it, and so do chats and tickets that
name nothing else ([picking a model](#picking-a-model)); Claude Code and Codex are the others to pick, where they're
installed. It runs GPT on the user's
[ChatGPT plan](#gpt-on-the-chatgpt-plan) once they sign in, and Claude on the plan Claude Code is signed in to
([through pi-claude-code](#claude-through-pi-claude-code)). The checks also give it a fake model.

**The helper** ([`helper/`](../helper)) is a TypeScript program on pi's SDK, compiled by Bun into one executable,
`agent-hub-pi`, which needs neither Node nor Bun. `program_path` finds it only beside the app (or in `target/helper/bin`
in a checkout), never on `PATH`; without it only this agent is missing. `--version` prints pi's version and `--models`
what it can run on (`--models openai-codex` adds the ChatGPT plan's, `claude-code` Claude's); `--sign-in`, `--refresh`, `--usage`,
`--reset` and `--title` are the [account's](#gpt-on-the-chatgpt-plan); anything else is a turn. App and helper exchange one JSON object a line
([`protocol.ts`](../helper/src/protocol.ts), [`ar_pi::wire`](../crates/ar-pi/src/wire.rs); change both together):

- App to helper: `open` (folder, model, effort, system prompt, tools, stored entries, the `claude` command and its
  found models, ChatGPT's used-up limit), `prompt`, `steer`, `recall`,
  `tool_progress`, `tool_result`, `token`, `token_failed`, `abort`.
- Helper to app: `ready`, the text, thinking and tool messages, `tool_call`, `tool_cancel`, `entry`, `steered`,
  `token_needed`, `limits`, `usage`, `compacted`, `handoff` (answered by the app's `handoff_done`), and last, always
  and once, `settled`.

**One helper per turn.** `settled` ends the turn and the session in one step (`Protocol::ends_with_turn`). The delivery
then has no session, so whatever waits starts a new helper rather than going to one that's exiting, and a message sent
into the turn that wasn't taken in goes back to the queue; one that was taken in has been reported by then. So a message
sent just as a turn ends arrives once. The runner (`ThreadRunner::end_with_turn`) stops listening and shuts the process
down in the background, with anything the turn left running. Its exit isn't an event of the thread.

**Its commands don't outlive it.** pi's `bash` starts each command's shell in a process group of its own. A stop, or
closing the helper's input, has pi kill the ones still running, but a helper that was killed can't, and a command left
in the background (`… &`) is no descendant of anything once its shell ends. So each launch gets a file of its own in
`commands/` beside `agents.json`, listed there and named to the helper as `AGENT_HUB_COMMANDS`
(`Protocol::records_commands`), and the helper's `spawnHook` has every command's shell write its process group to it
before anything else, on the command's own line. The [supervisor](../crates/ar-agents/src/supervisor.rs) ends those
groups, with their descendants:

- when the helper exits: after its turn, killed, crashed, or ended by the app mid-turn;
- when the app quits;
- at the next start, after the app crashed or was killed.

So what a command left running with `&` ends with the turn, and the tool's result says so. A recorded group is only ended while one of its
processes still has that `AGENT_HUB_COMMANDS` in its environment (`/proc` on Linux, `ps -E` elsewhere), since its id
can be given to another once it's gone. A command that leaves its group (`setsid`, a daemon) and then loses its parent
stays, as for the other agents, and so does one that replaces its environment (`env -i`). What the app runs itself
(`process_start`) isn't in any record. Windows has no process groups, and records nothing: a stop and a quit still take
the helper's tree.

**A command that outlives the turn is the app's.** The helper's `bash` takes `background: true`, and then asks the app
(a `tool_call` named `bash_background`, which the model is told of as no tool of its own) to run the command in the
shell pi would have. The app starts it as a [process](#processes) with `wake` set: it shows in the Processes panel,
its log, Stop and the `process_*` tools cover it, it has no timeout, and a bot's key is added as it starts and never
stored. Its end writes `notice` on it in the same transaction, so a crash can't lose it, and the app tells the thread
once, with the command, its outcome, how long it ran and its last lines, as a message, then clears it. Nothing is told when whoever started it stopped it, or its thread was done or
deleted, or its bot deleted (which stops the commands of the bot's thread and of the workers it
stops). While one runs, or waits to be told of, its thread shows as running in the background and
its ticket counts as at work; that's read from the processes, not from `ThreadMeta::background`, which is for work
inside an agent's own process. A quit stops it, and its thread hears so at the next start; the app never runs it again.

**A bot's command makes way.** In a bot's own thread the app runs every `bash` command, so the bot stays reachable: the
helper gives pi's `bash` an `exec` that asks the app (a `tool_call` named `bash_run`, no tool of the model's), and pi
still cuts the output and says how the command ended. The app runs it without a terminal
([`ar_pty::plain`](../crates/ar-pty/src/plain.rs)), its output in a log the helper reads. The helper sends only the
variables it changed (`PATH`, `PI_*`); the app has the rest, adds the bot's key, and stores none of it. The
runner ([`runner::commands`](../src/runner/commands.rs)) answers the call when the command ends, or before:

- After 2 seconds it's listed among the bot's processes, with Stop on its page. One that ends sooner leaves no record
  and no log.
- From then on it's handed over once a message sent into the turn waits to be taken in (`Delivery::awaits_taking`),
  and in any case after 2 minutes (`AGENT_HUB_COMMAND_WAIT` seconds in a debug build). The call is answered with the
  output so far and says that the result comes as a message. Batched updates don't make a command give way: they wait
  for the turn to end.
- A later command of the same reply isn't started when pi runs the reply's calls in order, and says so.
- `HandOver` is written before the call is answered, and refused once the command has ended. The runner decides on its
  own thread, so a command's end is either the call's result or told of, once.
- The result carries what it wrote since, within `bash`'s limits. It's an `Origin::Command` message: it starts a turn or
  joins the running one, goes behind what the user wrote, and those that wait go as one. A `background` command of a
  bot is told of so too.
- A stop, or the turn's end, ends what the turn waits on and what its commands left running with `&`, never what was handed over;
  what that leaves ends with it. The process groups are recorded in one commands file of the app's, so they end with it
  and after a crash. The bot isn't told of one a turn waited on as the app stopped: the restart message covers that.

Ticket workers and other chats run their commands in the helper.

**Its conversation is stored in Agent Hub alone.** pi's conversation is a chain of entries (messages, tool results,
model changes, summaries). The helper reports each as pi adds it, the app keeps it beside the chat's items
(`context_entry`, see [Storage and versions](#storage-and-versions)), and the next helper is given them in `open`:

- An entry is kept as the exact text the helper sent, never parsed and written again, which could change what the
  model is sent. It's a `ContextEntry` in the events, with its id, its parent's and the chat item it belongs to.
- `settled` comes after the turn's last entry, and the runner saves the conversation before it starts a helper
  (`ThreadRunner::save_conversation`). When it can't be saved or read, no turn starts and the thread says why.
- After a kill, the turn goes on from the last entry stored. A half-written reply was never one, so the model isn't
  sent it, though the chat shows it. A tool call without its result is sent with "No result provided".
- pi stores a message only once it takes it in, which is after a summary it makes first. What the chat has and the
  entries don't goes along with the next message (`Unheard`), marked as not having arrived.
- A bot's part of the prompt (who it is, its instructions and memory: `StartOptions::bot`) goes to the helper apart
  from the rest, and is a section of pi's prompt of its own. pi keeps sections in the conversation, and the helper
  reuses the one there is (`botSection` in `helper/src/bot.ts`), so editing the bot's memory doesn't change what every
  later request starts with and undo the provider's cache. A conversation that starts anew gets today's, as does a
  compaction ([A bot's fresh sessions](#a-bots-fresh-sessions)).
- A summary (compaction) is one more entry. The ones it stands for stay stored and aren't sent to the model, nor to
  the next helper: `thread_data::context` reads from the end back to the first entry the last summary keeps
  (`ContextEntry::keeps`), so a long conversation costs no more to open. pi reads the tools a conversation has from its
  system messages, so the helper puts the summary's copy of them first (`rooted` in `helper/src/turn.ts`). The last
  message the agent was sent is still looked for further back.
- Edit and resend cuts the chat's items and the entries at the same place, in one action.
- Another model of the same agent takes the conversation up as it is, and summarizes first if it has less room.
- A chain that starts anew (an entry without a parent, as after another agent had the thread) is the current one;
  those before it stay stored and aren't sent.
- When entries are missing, damaged or of another format, a new conversation starts from the chat through the handoff
  text, and a line in the chat says so.

`ar_pi::ENTRY_FORMAT` is the version of pi's entries that this build reads, and each stored entry has its own. An
update of pi that changes the format needs a [data migration](#data-migrations) of the stored ones, tested with entries
recorded before it; `tests/fixtures.rs` fails until the constant follows. The fake model writes what it's sent to the
file `AGENT_HUB_PI_FAKE_LOG` names, which is how the checks compare it before and after a kill.

**What it never does.** It keeps no session file; pi's folder is `pi/` in the app's data, and `~/.pi` is never read or
written. Nothing of the repo's configures or runs in it: no `.pi` extensions, no `.env`, no `bunfig.toml` (Bun's own
autoloading is off, and the build replaces pi-claude-code's launch of a script through `BUN_BE_BUN`, which would run a
repo's preload, with `agent-hub-pi --inert-mcp`). It gets no `ANTHROPIC_BASE_URL` or `ANTHROPIC_AUTH_TOKEN`
(`Protocol::env_remove`), and refuses to run with them. It downloads nothing: pinned `rg` and `fd` come beside it, in
`libexec/agent-hub`.

**Its worktree** is made by the app, not by an adapter: before a new thread's first session, the runner
(`ThreadRunner::ready_own_folder`) calls `ar_repo::worktree::create`, which adds `.agent-hub/worktrees/<name>` on the
branch `hub-<name>` from the main checkout's `HEAD` and lists the folder in the repo's local excludes, and records it
as the thread's `session_folder`. If it can't be made, or is gone later and can't be made again, the thread stops with
an error; it never falls back to the main checkout. The folder is one of `AGENT_FOLDERS`, so removing, restoring and
sweeping it is the same as for the other agents' ([Git state](#git-state)).

**What a repo sets up in a new worktree** is left to Git's `post-checkout` hook, which `git worktree add` runs in the
new folder (its first argument is all zeros then) whether the app makes the worktree, makes a removed one again, or the
user does in a terminal. The app has no setting of its own for it and runs no script a
repo ships: a hook is there only because the user installed it. Git waits for the hook, and the app for Git on the UI
thread, so slow work belongs in the background. This repo's hook, [`seed-target.sh`](../scripts/seed-target.sh), gives
the worktree a copy-on-write copy of the dependencies built in the main checkout
([Development](development.md#dependencies-in-new-worktrees)).

**Instructions and skills** ([`instructions.ts`](../helper/src/instructions.ts)). pi loads the `AGENTS.md`, else the
`CLAUDE.md`, of the folder and of each one above it; a worktree's file replaces its main checkout's. pi doesn't follow
`@path` imports, so the helper adds each imported file after the one that names it: outside code, up to five deep, each
once, and only within the repo of the file that has the import, so a repo's text can't have a file from elsewhere sent
to the model by itself. Before the repo's comes the user's own `~/.claude/CLAUDE.md` (or `CLAUDE_CONFIG_DIR`'s), whose
imports may be anywhere in the home folder. After it comes the index of Claude Code's memory of the repo
(`projects/<main checkout's path>/memory/MEMORY.md` there, its first 200 lines), with a line that says whose notes they
are and not to change them. Nothing there is ever written by Hub. A bot's own thread goes without it, having a memory of
its own, and so does everything when `CLAUDE_CODE_DISABLE_AUTO_MEMORY` is set.

Skills come from `.agents/skills` and `.claude/skills`, in the repo and then in the home folder; the first of a name
counts. The model sees their names and descriptions and reads the file of one it needs. The `/` menu lists the same ones,
read from the files by the app ([`ar_pi::config`](../crates/ar-pi/src/config.rs), on the reader shared in
`ar_agents::config`) as each session starts and when it asks what Hub offers. A message that starts with `/name` shows
as it was typed, and the helper asks the model to use that skill, by its name and file (`withSkill`), so one the model
isn't told of (`disable-model-invocation`) works too.

**The app's tools run in the app.** There's no MCP server for this agent: `StartOptions::app_tools` holds the catalog
(`ar_tools::mcp::catalog`), with the same tools per role, definitions, answers and refusals as the
[MCP server](#app-mcp-tools-and-ipc). A call comes as `tool_call` (`Event::AppToolCall`); the runner runs
`ar_tools::mcp::call` on a thread of its own, with a host that sends its requests straight to the workspace
(`ipc::App::Itself`) instead of over the socket, and answers with `tool_result`. A stop sends `tool_cancel`: the answer
is dropped, though a change already asked for is still made. Calls in one reply run one after the other.

- The everyday tools (`EVERYDAY` in `ar_tools::mcp`: the ticket, its plan, comments and completion, the steps, pull requests;
  for a bot `BOT_EVERYDAY`: tickets, other threads and pull requests) are declared from the start. The others are
  declared only once pi's `tool_search` finds them, and stay so in later turns. `SEARCH_GUIDANCE`, in the system
  prompt, says what there is to search for.
- Questions are the adapter's own tool, `ask_user`. It becomes a permission request with a `Prompt`, so it has the
  same card, notification and routing to a bot as Claude Code's.
- Plans are approved on the ticket, through `task_plan`, as for every agent; there's no plan mode in a chat.

**Access.** It always has full access: no rules, no sandbox, no permission cards. The permission mode, which has no
setting any more, is what threads on Claude Code or Codex go by: Auto, unless Full access was chosen when it had one.

#### Picking a model

Every picker shows the agents' models (`AgentOffer`) the same way ([`src/ui/models.rs`](../src/ui/models.rs)): a tab for
each agent installed (`Catalog::installed`), Claude Code, Codex and Hub, with its logo, open on the current one's. An agent
that isn't installed has no tab. Hub's tab has its models under Claude and ChatGPT, with a Sign in in place of those of a
provider that isn't signed in; Claude Code's has the same Sign in, and Codex's says the command. A pick carries the agent
with the model (`OnPick`). A bot's picker has Hub's models alone (`From::Hub`), so no tabs. The chat's picker has the
effort under it; a ticket's leads from the agent to its models to their efforts, and typing finds the models of all.

A model of another agent picked in a started chat carries it on there with the next message
(see [below](#continuing-a-thread-with-another-agent)); picking one of its own again before that takes it back.

- **The default model** (Settings › Models) starts new chats, and tickets without a model. It's a model of
  `Settings::default_agent`, kept in `default_model` (`Settings::own_default` when that's Claude Code's or Codex's own); a
  model of Hub's is Hub's whatever stands beside it, as tools set it alone. `agents::default_model` is the nearest there is to it on
  Hub, which is what bots start on, and everything else too while the default's agent isn't installed; unset, it's the
  first Hub lists: the newest Sol, or Claude's own default with only Claude signed in. A thread, bot or ticket keeps the
  one it started on when it changes.
- **An installed agent is offered** (`agents::offered`), whatever `Settings::agents` holds, which is kept for earlier versions.
- **`agents::nearest`** ([`src/agents/nearest.rs`](../src/agents/nearest.rs)) is the one place that turns an agent, model
  and effort into a model there is on Hub: the same one, else the newest of its family (the words in the listed ids: `opus`,
  `sol`), else its provider's usual one for the work (`Use`): Sonnet for a ticket, Fable for the strongest, Opus to plan
  and Claude's default for a chat or bot; the newest Sol, or Astra for the strongest, on ChatGPT. An effort the model
  lacks becomes the next lower one.
- **Tools** take `model` alone, as a full id or a short name, for a model on Hub. `agent` is `claude` or `codex` for the
  agent itself where it's installed, on its own default or a `model` of its own list (`agents::asked_itself`). Where it
  isn't, and for bots, the name stands for its provider's models on Hub (`agents::asked`). Either answers with the model it
  took when that's another, and refuses an unknown name with those there are. In `task_list`, `claude` and `codex` find
  tickets by provider, on whichever agent (`AgentSpec::is_of`).
- **What work runs on** shows as its provider's logo and the model's name on Hub, and as the agent with its model on the
  others (`Catalog::face`), before its first turn too.

For checks about Claude Code or Codex themselves, `AR_TEST_AGENT=claude` (debug builds, `agents::old_agent_hook`) has all
new work start on one of them, bots included.

**The web tools** are the helper's own ([`web.ts`](../helper/src/web.ts)), the same names and schemas on every model,
and shown as `WebFetch` (and `WebSearch`) as the other agents' are.

- `search_web(query, domains?)` searches on the plan the thread's model runs on, and is only offered to a model whose
  plan has a search. Its result lists the sources as links first. A turn searches at most 30 times, one at a time, and a
  search is told the query and nothing of the conversation.
  - *GPT* posts to `backend-api/codex/alpha/search` with the plan's sign-in, where the Codex CLI searches
    ([`chatgpt.ts`](../helper/src/chatgpt.ts)), with 30 s for the answer. It's an alpha interface: an answer of another
    shape is an error the turn goes on from, and no other service is tried. Its refused token and 429 are handled as a
    model request's. A used-up limit holds searches as it holds the model's requests
    ([below](#gpt-on-the-chatgpt-plan)). How a search counts against the plan isn't stated anywhere.
  - *Claude* runs a short `claude -p` of its own ([`claude.ts`](../helper/src/claude.ts)): Haiku with only `WebSearch`,
    no settings, MCP servers, skills or saved session, in the empty `pi/search` folder and the helper's process group,
    with 60 s for the answer. It gets no `ANTHROPIC_API_KEY`, and doesn't run at all where Claude Code would bill an
    API key or a cloud provider. What's taken is the tool's structured result, not Haiku's words about it. Its
    `rate_limit_event`s go through the [usage credits guard](#claude-through-pi-claude-code) as a turn's do: a charged
    search stops the turn and holds Claude, and as with any request, that one can be charged before it's seen. A search
    counts toward the plan's limits.
- `read_page(url, offset?)` reads in a process of its own, `agent-hub-pi --read-page` ([`page.ts`](../helper/src/page.ts)),
  since converting a page can take forever: it's killed after 30 s or by a stop, gets no token and an environment with
  nothing in it, and keeps no cookies or files.
- Only `http` and `https`, without a user name or password, and only public addresses: a bare address is checked as
  written, a name by every address it resolves to, at the lookup the connection itself makes, so what's checked is
  what's connected to. Loopback, the local network, link-local, carrier and reserved ranges and IPv4 inside IPv6 are
  refused. Each of up to 5 redirects is checked again. This stops accidents and simple tricks; it isn't a wall, since
  `bash` reaches the local network.
- A download has 20 s and 10 MB, counted after decompression. HTML becomes Markdown (`turndown`), a PDF its text by
  page (`unpdf`), text, JSON and XML stay as they are, and other types are refused. No JavaScript, sign-in or proxy.
- A call gives 40,000 characters and `offset` reads on. The source comes first, which is what a summary of the
  conversation keeps (it sees a result's first 2,000 characters). The page's own words are between marks with a random
  id that say they're data, not instructions. That lowers the risk of a page steering the model, without removing it:
  the agent has full access.
- The checks serve one made-up `.test` host from this machine (`AGENT_HUB_PAGE_HOST=name.test=127.0.0.1:port`, taken
  in that form only).

**The user's MCP servers** are connected to by the app, not by the helper and not through the
[gateway](#the-gateway), with the app's own pool ([`ar_tools::gateway::Pool`](../crates/ar-tools/src/gateway/pool.rs)).

- *The catalog.* The probe keeps each server's tool definitions (`mcp_tools`) as it last listed them, so a turn starts
  without starting a server. They join `StartOptions::app_tools`, all `searched`, named `mcp__<server>__<tool>` (made
  one every model takes: letters, digits, `-` and `_`, at most 64, the same every time). The system prompt names the
  servers and nothing else of them: a server adds its name to what a first request holds (about 17 tokens for the
  sentence with the first, about 2 for each more), and its tools nothing until `tool_search` loads them. A server from
  before tools were kept is checked at its first turn and there from the next.
- *Connections are a thread's own*, started in its folder (unless the server has one of its own), so no thread sees
  what another left in a server. MCP has no reliable way for a server to say it's stateful, so this is the default.
  Two kinds are shared: a server with **Share between threads** on (in its form in Settings, shown while the agent is
  enabled), and one at a URL that gives out no session id, whose calls then run side by side. Bot scripts use the
  shared connection, as before.
- A connection is closed after 10 idle minutes, when its thread is done, deleted or loses its worktree, and when its
  server changes; a change to one server leaves the others' alone, and a refreshed token is no change. The first answer
  over a connection carries the server's instructions, and says it's a new one if the thread had one before.
- *A call* runs on a thread of its own with the gateway's 10-minute limit. The server's progress goes to the helper
  (`tool_progress`; the chat doesn't show it). A stop sends `notifications/cancelled` and drops the answer. Text,
  images and failures come back as they are; a text longer than 100,000 bytes is cut.
- Local servers are [supervised](#sessions-and-message-delivery) like agents: each in a process group of its own,
  recorded while it runs, ended with the app and reaped after a crash.
- *Whom a server is for.* A program's arguments may have `${AGENT_HUB_THREAD}` (the ticket's key, the bot's name or
  the chat's title) and `${AGENT_HUB_SCRATCH}` (the thread's scratch folder), filled in as its connection is made
  ([`gateway::Owner`](../crates/ar-tools/src/gateway/owner.rs)). The shared connection's are "Agent Hub" and a folder
  in the app's state. The gateway's servers get the same.

**The browser** is one of those servers, [Playwright's](https://github.com/microsoft/playwright-mcp) in the user's own
Chrome through Playwright's extension. [`gateway::browser`](../crates/ar-tools/src/gateway/browser.rs) has
its command (a pinned version, its options and the name of the token's variable). To the sessions it's a server like any
other; Settings › Integrations shows it as an integration, Browser, instead of in the list of MCP servers
([`src/ui/settings/browser.rs`](../src/ui/settings/browser.rs); the first added, should there be more, as
`src/mcp.rs::browser` finds it).

- *Setting it up* asks for the extension and then its token, never for a command. The dialog starts Chrome, found where
  Playwright looks for it, with `--profile-directory` and the page: the extension's in the Chrome Web Store, or its own
  `manage.html`, which shows the token. Whether the extension is there is whether its folder is in the profile's
  `Extensions` (nothing in it is read), looked at every 2 seconds while the dialog asks for it; when that can't be told,
  nothing is held back. On Wayland Chrome may open behind the app: GPUI gives an activation token only to the pages it
  opens itself, which can't name a profile. The checks have a stand-in for Chrome (`AR_TEST_CHROME`, debug builds only).
- *The row says* On with the profile, Off, or why the server didn't start, and not that it's connected: the probe reaches
  neither Chrome nor the extension, so it doesn't prove the token.

- *Tabs are a thread's own.* The extension gives each connection its own tabs and tab group, and it reaches no
  others. `--session-name` names the group after the thread, and `--resume-session` takes a free group of that name up
  again, so tabs outlive the 10 idle minutes and a restart. The token (`PLAYWRIGHT_MCP_EXTENSION_TOKEN`) connects
  without a dialog.
- *The Chrome profile* is the one the extension is in: `--profile-dir-name` with its folder (`Default` when left out).
  The dialog reads the profiles' names, and which was used last, from Chrome's `Local State` (`gateway::browser::profiles`,
  where Playwright looks for it, and nothing else from it), and changes the option in the command. A new one gets the
  profile used last, unless only another has the extension. With one profile, or no file to read, there's nothing to
  pick. Each profile's extension has a token of its own, so another profile asks for its token too.
- *Screenshots bring their tab to the front.* Chrome (157) draws no tab that isn't in front of its window, so with two
  threads in one window most screenshots timed out. The script given with `--init-page`
  ([`browser_init.cjs`](../crates/ar-tools/src/gateway/browser_init.cjs)) has each bring its tab forward first and try
  again when another's came between: up to four threads at once, 200 screenshots, none failed. This rules out `--background`,
  with which the extension ignores being asked to. Clicks, keys and page scripts work behind.
- *Files* go to the scratch folder (`--output-dir`): by default the server writes `.playwright-mcp/` where it starts,
  the thread's repo.
- *How it's used* is told with the first answer over a connection, since the server says nothing itself: several
  actions in one `browser_run_code_unsafe` (what Claude in Chrome's `browser_batch` did), and JPEG screenshots at CSS
  scale, whose pixels are the coordinates to click.
- To change the pinned version, try it with the extension and the script first, in a Chrome of its own
  (`--executable-path` with a wrapper that sets `--user-data-dir`), never in the user's.

#### GPT on the ChatGPT plan

pi's `openai-codex` provider, at `chatgpt.com/backend-api`. The app keeps the sign-in ([`src/chatgpt.rs`](../src/chatgpt.rs));
the helper does everything that speaks to OpenAI ([`account.ts`](../helper/src/account.ts),
[`chatgpt.ts`](../helper/src/chatgpt.ts)), and [`ar_pi::account`](../crates/ar-pi/src/account.rs) is what the adapter
and the app share. Secrets go to and from it on stdin and stdout, never in arguments or the environment.

- **Signing in** is Sign in on the row in Settings › Models, in a picker or in setup, or `agent-hub sign-in chatgpt` in a terminal (`--device`
  for a code entered on another device; it needs neither a running app nor a keyring). Both run the helper's
  `--sign-in`. From the app ([`src/ui/subscriptions.rs`](../src/ui/subscriptions.rs)) it's a supervised process
  ([`src/login_process.rs`](../src/login_process.rs)) that goes on with Settings closed and ends with the app, on
  Cancel or after 15 minutes. The app opens the browser and keeps the link to copy. The browser comes back on port
  1455; when something else has it, the row says so and takes the address the browser ends on, pasted. Sign out
  forgets the tokens.
- **Kept** in the system keyring (`Agent Hub: ChatGPT sign-in`), else in `chatgpt-sign-in.json`. A new sign-in, from
  the command or from a refresh, is first written whole to `chatgpt-sign-in.new.json` (mode 0600); the running app looks
  every second, moves it to where it's kept and removes it. An
  `invalid_grant`-like refusal of a refresh (400, 401, 403) signs out; another failure keeps the sign-in.
- **Refreshing.** A refresh token works once, so the app alone refreshes, one at a time, 5 minutes before the access
  token expires or when the backend refused it. Whoever waited gets the token the one before got.
- **A turn's token.** `open` carries the access token and its expiry, never the refresh token. The helper asks for
  another with `token_needed` (`refused` names a token the backend answered 401 to, which is retried once) and the app
  answers `token` or `token_failed`, only to the session that asked. The session traces have tokens redacted
  (`Protocol::traced`).
- **Models** are what pi knows of the plan, the newest Sol first (a thread's default), with each model's efforts from
  `low` up. Signed out, there are none and the agent's readiness is `SignedOut`.
- **Usage** is the [plan's](#usage-limits), one record with Codex's threads. `--usage` reads `wham/usage`: the plan's
  windows, those of the limits beside it (`additional_rate_limits`, which never say that the plan is used up) and how
  many banked resets there are, with `wham/rate-limit-reset-credits` for each one's expiry. When these can't be read, the
  windows still show. `--reset` redeems one the user confirmed (`…/consume`), with an idempotency key and only for the
  account that offered it, which is kept as a digest. They're the calls the Codex CLI makes, not a public API.
- **Usage credits.** Past a limit the account may go on by spending credits it has, by itself, so Hub sends the
  backend nothing at a used-up one, with or without credits (`UsageStatus::used_up`, whoever reported it). A report with a window at 100% says the plan is limited
  until it resets, whether it comes from headers, a stream event or the usage answer. The helper then holds every
  further request of the turn, its summaries' and searches' too, on either transport
  (`guard` in [`chatgpt.ts`](../helper/src/chatgpt.ts)); the app gives each new turn what its usage record says
  (`StartOptions::used_up`, `open.usedUp`), and asks for no chat name meanwhile. A held request fails the turn as a
  refusal does: the thread pauses and goes on by itself after the reset, and Resume now pauses it again until then.
  What can still be charged, **before the app has seen the limit**:
  - the request that crosses it, and its search;
  - one request of each turn or chat name when the limit was used up elsewhere (Codex, ChatGPT, another computer)
    since the app last read it;
  - one request of each turn running beside the one that saw it, since a running helper isn't told.
- **Chat names** come from the plan's smallest model at low effort (`--title`), for chats on Claude too. With only
  Claude signed in, Haiku names them through a `claude -p` of its own with no tools, settings or saved session
  (`title` in [`claude.ts`](../helper/src/claude.ts)). None is asked for while the plan that would answer is used up or
  held (`ThreadRunner::naming_held`), nor signed out of both.
- **Stand-in.** `AGENT_HUB_CHATGPT_URL`, taken only as an `http` address of this machine, sends the sign-in and the
  backend to [`scripts/fake-chatgpt.py`](../scripts/fake-chatgpt.py) in the checks.

#### Claude through pi-claude-code

The extension ([pinned](../helper/package.json) to a commit of `github.com/earendil-works/pi-claude-code`; the npm
package of that name is someone else's) runs `claude -p` with the user's login behind a relay on this machine, once
per model request. pi keeps the conversation and runs the tools, so a thread goes from GPT to Claude and back as it
does between two models of one provider. [`claude.ts`](../helper/src/claude.ts) is what the helper adds around it.

- **Which `claude`:** the settings' command for Claude Code, else the one found. Only
  a sign-in to a Claude plan is run: with an API key's, no Claude model is listed.
- **Models** are what Claude Code lists, which takes about a second, so only the app's probe asks. The catalog keeps
  the found list (`ModelOption::detail` holds each model's row) and gives it to every turn (`StartOptions::models`). A
  turn asks only when nothing is kept.
- **Usage** is the Claude [plan's](#usage-limits), one record with Claude Code's threads. Each `rate_limit_event` updates
  it, and it's read through Claude Code. A plan limit pauses Claude threads and leaves GPT ones alone.
- **Usage credits.** The extension's guard fails a turn whose response was charged to usage credits, and no further
  request of that turn is made. It acts after the response, so **that one response can still be charged**; turning
  usage credits off at claude.ai/settings/usage is the only full protection. The app also pauses the thread and holds
  Hub off Claude until the reset (5 hours when none is told): `held_until` on the Claude plan's record
  (`UsageAction::Hold`), which a later usage read doesn't lift, survives a restart and applies to every Hub thread on
  Claude. Claude Code's own threads aren't held by it.
- **A model picked while a turn runs** is the next turn's. What the running one says of usage, its charge, its retry
  and its sign-in gate stay its own plan's (`ThreadRunner::running_plan`). If it's refused or charged and the picked
  model is on the other plan, the thread isn't paused: the turn fails, and the next message goes on the picked model.
- **Environment.** The helper goes without `PI_CLAUDE_CODE_ALLOW_USAGE_CREDITS`, which would lift the guard,
  `PI_CLAUDE_CODE_COMMAND` (the app sets the command itself), `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN`.
- **Signing in** is Claude Code's: the app runs `claude auth login --claudeai` (supervised, as the ChatGPT
  sign-in) with itself as the `BROWSER` (`browser::relay`): the page Claude Code would open, which comes back to it
  by itself, is opened by the app, which brings the browser to the front. It takes the address Claude Code prints (the
  one ending on a code) to copy and writes a pasted code to its input;
  `claude auth status` says the state and `claude auth logout` signs out, after asking, as that's everywhere on the
  computer. The app never reads Claude's credentials. A thread that needs either sign-in has its button
  (`Adapter::needs_sign_in`).
- **Sign-in and errors** are the plan's: the sign-in gate, the retry of a transient failure and the hints are Claude
  Code's. A refusal of third-party use or a charge says a ChatGPT model can go on. A failure that looks like a changed
  CLI names the version installed, the one last tested (`ar_pi::TESTED_CLAUDE`), since Claude Code updates itself, and
  the older ones its installer kept beside it, to choose as Claude Code's Command in Settings.
- **No process is left.** The helper closes its `claude` processes before it disposes of the session, and they stay in
  the helper's process group, so whatever ends a helper ends them. A killed helper can leave the extension's
  `pi-claude-code-*` folder in the temporary folder.

The checks run it against [`scripts/fake-claude.py`](../scripts/fake-claude.py).

pi has no event for an entry it saves, so the helper wraps the private `SessionManager._appendEntry`, and the build
patches lines of its packages ([`build.ts`](../helper/build.ts)): each fails loudly, in the build or the tests, when an
update changes what it relies on.

### Chat names

A thread's title comes with its source (`ThreadMeta::title_source`): `first_line` (the first line of its first
message, cut at 60 characters, which `ThreadRunner::meta` recomputes until something names it), `auto`, `person` or
`agent`. Every change of name is `ThreadAction::Rename { id, title, source }`, which cleans the title (one line, at
most 80 characters; an empty one is refused) and holds the rules for every caller: a person's or an agent's name
always wins; `auto` only names a thread whose source is still `first_line`, so it happens once and never after a
rename. `ThreadAction::Save` from a runner that hasn't heard of a better name keeps the stored one. The conversations
list and History search read the title from the data, so a new name shows in both at once; the runner takes a name
given elsewhere through `WorkspaceView::rename_thread` and its follow of the threads.

After a chat's first turn ends without error, `ThreadRunner::name_after_first_turn` asks for the automatic name if the
chat is a user's own or a bot's with the user, isn't a ticket's, has exactly one message and a reply, and is still
named by its first line. The request is `Adapter::name_chat` on the chat's agent: one supervised CLI run in an empty
temporary folder, on a small model with no tools, no MCP servers and no session kept (Claude Code: `claude -p --model
haiku --tools "" --strict-mcp-config --no-session-persistence`; Codex: `codex exec --ephemeral` with `mcp_servers={}`
at low effort, since app-server generates no names), whose answer `ar_agents::title::clean` turns into a title or
drops. It is not a thread, a turn or an item. A failure or timeout is logged and leaves the first line; the chat is
not asked again, since a later turn or restart no longer holds exactly the first turn.

### Whom a bot's turn answers

A bot's own chat holds what the operator and the bot say to each other. Which turns those are is one rule,
`ar_agents::transcript::Turns`, read off the items alone, so the runner, the chat, a restart and old conversations agree.
Each stretch of a conversation has one of `Answers`: `Chat`, `Inbox` and `PullRequest` (see
[What bots write to the inbox](#what-bots-write-to-the-inbox)), or `Nobody`.

- **The chat** is answered by a turn on the operator's own message, and by what goes on with one: after a restart, a
  pause, a usage limit, a failure or a handoff (`prompts::AppPrompt`), on the answer to a question the bot asked, and
  when asked for a missing answer. While the operator's message waits for an answer (`owes_answer`), whichever turn
  comes next answers it. Their message in the middle of any turn has the rest of it answer them; what came before stays as
  it was. A message of the app's in the middle of their turn changes nothing.
- **Nobody** is answered by a turn on a notice, a ticket, a worker, another thread, a script, a review round or a fresh
  session's handoff, nor by one that goes on with it.
- **What a command comes to** is for whom the turn was that left it running, found by the command's id in that call's
  output. An agent that follows its work itself (`run_in_background`) doesn't say which ended, so it counts as the
  chat's while any of the chat's may still run. Once the operator writes, what still runs is the chat's: they may have been
  told of it.
- **When the items don't say**, such as a command from before what's at hand, it's the chat's. Words that show needlessly
  do less harm than an answer that folds.
- **In the view** (`ui::chat::worked`) a turn that doesn't answer the chat is one row from its start to its end: the
  notice's own, named by what started the turn ("Automation · Check in · Worked for 5s · 2 tools", "Working…" while it
  runs). It opens to the notice's text, then the bot's words, calls, cards and pull requests in order, and what else it was
  told meanwhile. `Turns::starts_at` keeps two turns in a row apart. A notice nothing came of is its row alone, and a turn
  the bot began by itself has a "Worked" row. Questions to the operator, errors and stops show outside it. The row is
  kept open by its first item (`UiState::worked_open`; one opened before any work came of it, by `updates_open`), so it
  stays as it is while the turn grows and ends. Nothing stored changes, so older updates fold as well.
- **Nothing is unread** for such a turn: it's no news (`ThreadRunner::quiet_end`), so the bot's row gets no dot. Its words are still the reply to a thread that
  waits for one. A failure is an entry as before, and a usage limit shows in the chat and on the bot's row.
- **The bot is told** by `bot_prompt`, which reaches bots on every agent: what the operator needs goes on the ticket or
  the pull request it's about, or to their inbox as an update or a message, and the rest nowhere.

- **A turn can end without a reply.** The bot's last words are exactly `NO_REPLY` (`transcript::NO_REPLY`), or
  it has none. The item is stored as it came. A turn that ended with the word and that no operator message
  started or joined (`in_silent_turn`) has no reply, its earlier words included, which fold into its "Worked" row. The
  word never shows in a bot's chat, even as it streams in, and `thread_read`, handoffs, find and export leave it
  out. Such a turn is no news (`ThreadRunner::quiet_end`; an earlier reply's dot stays) and passes no reply
  to a thread watching or waiting for the bot.
- **Pull request comments stay on the pull request.** An operator's comment reaches the author in the same
  thread, with instructions to reply there and end with `NO_REPLY`. The chat starts a closed "Answering your
  comment on PR-…" row for the turn; opening it shows the work. Once done, the chat keeps the folded range
  with the comment's review id. Its words are not replies and it's no news. If the agent didn't
  post a comment there and left final words other than `NO_REPLY`, those words still show as a chat reply.
  A message steered in from the operator returns the chat to normal from that message on, and a failure or
  stop still shows its error or notice.
- **The operator is always answered.** The runner notes that their message started or joined a turn
  (`answer_owed`; a slash command doesn't count). If a turn then finishes with nothing said to them since
  (`Turns::answered_operator`: words before a last `NO_REPLY` count), the chat is
  unread, a dot on its row, when it's off screen, and the bot is asked once for the answer, a message of the app's that shows as a line ("Asked
  for an answer"). It isn't asked while background work will bring it back, or while another message of the
  operator's waits, and a turn they stopped owes nothing. A turn a usage limit refused goes on by itself after the
  reset only if it owes an answer (`Turns::owes_answer`, read off the conversation, so a restart doesn't matter).
- **Batches fold too.** A batch of notices (`ar_agents::delivery::is_batch`) is one row in a bot's own chat
  ("2 updates: AH-315, AH-313"), which opens to its cards; which are open is kept in `UiState::updates_open`.
  The transcript, and so what `thread_read` gives, is the batch as it was. Sent along with the operator's message,
  the bot gets it under a heading that says it's the app's (`after_users`). Editing that message puts the batch
  back in the queue (`NoticeBatch::sent`).
- **A turn that answers the chat folds its notes once it ended.** `ui::chat::worked` folds a turn's thoughts and tool calls into
  "Worked for …" rows, with what the agent says between them. In a bot's own chat, once the turn is over, what the
  bot said before its final message is part of the row too, so one row opens to the notes and calls in order. The last
  message before each message to the bot (the operator's or the app's), before a stop or an error, and before a fresh
  session stays, as does a message with cards, and what asks or asked the operator. `Transcript::turn_start` (not
  stored) is where the running turn begins, whose messages all show. A turn the agent starts by itself, as when
  background work ends, has no message before it, so `TurnFinished` marks the turn's last message as the one it
  ended with (`ends_turn` on the stored item), which stays too; threads saved before that read such a turn as part
  of the one before. An open row stays open
  when rows merge, and one the operator is reading, scrolled up, opens rather than move under them. It is display
  only: find opens the row holding its match, and copying, exports and `thread_read` are as before.

### A bot's fresh sessions

A bot's thread is one conversation over many sessions. When its session's context exceeds 150,000 tokens
or the session is a week old (`ar_store::bots::needs_rollover`), the runner has the bot hand
over to a fresh one (`ThreadRunner::hand_over_if_due`), out of sight:

1. After a successful turn, the runner briefly holds delivery while it waits for the context
   report. It can start a handoff between turns, with no background work running and no failed
   or stopped turn holding the queue (`Delivery::is_between_turns`). Queued messages, including
   batches of notices, wait for the fresh session.
2. The runner reserves the session (`Delivery::reserve`) and sends `HANDOFF_REQUEST` itself: the
   bot brings its memory files up to date and replies with the first message of its next
   session. That turn is followed in a transcript of its own (`Handoff`), so neither the request
   nor the reply joins the conversation, is saved with it or reaches the thread's task and
   watchers; what the turn asks permission for is refused. The thread shows as working
   (`Activity::HandingOver`), its saved state stays idle, and what's delivered meanwhile (the
   user's messages, task notices, automations) waits in the queue without being held.
3. When the turn ends, the runner ends the session, forgets its id, keeps the handoff as the
   bot's `checkpoint.md`, and records a hidden `Item::FreshSession` with the bot's name and
   handoff. The fresh session starts at once with the handoff as its first message
   (`handoff_prompt`, a hidden `Origin::Handoff` message), ahead of what waited.
4. Stop, or the agent's usage limit refusing the turn, puts the handoff off: the session stays,
   what waited goes to it, and it hands over after a later turn. Any other failure falls back to
   a fresh session that starts with the next message, from the bot's memory and its last
   handoff (in the system prompt).

A runner follows one session at a time by a count (`listening`): the events of a session it
ended, its exit included, are never heard, even those already waiting when it ended.

**A bot on Agent Hub's own agent** keeps one session's conversation, since each turn is a process of its own and pi can
compact a conversation in place, also in the middle of a turn. The handoff is what stands for the compacted part
(`helper/src/bot.ts`):

1. The runner gives the helper `bot` in `open` (`ar_agents::BotSession`): the part of the prompt about the bot, the
   request (`COMPACT_REQUEST`), the threshold (150,000 tokens; `AGENT_HUB_HANDOFF_AT` in a debug build) and whether it's
   due by age, a week. The helper raises pi's reserve so that pi compacts at the threshold, and compacts before the
   turn's message when it's due.
2. In pi's `session_before_compact`, the helper runs a second session on a copy of the conversation, with the same
   session id, prompt and tools, so the provider has it cached. It's asked for the handoff, and can use its tools to
   save to memory. Its text, tools and entries are reported to nobody; its use of the plan is.
3. The helper sends `handoff` with the reply. The runner writes `checkpoint.md`, rereads `instructions.md` and
   `MEMORY.md`, and answers `handoff_done` with the bot's part of the prompt as of now and the summary
   (`compacted_prompt`). The helper puts that part in the conversation and gives pi the summary. The turn goes on, and a
   bot's thread shows no "Compacted" mark.
4. Every compaction renews the bot's part, since it takes the provider's cache anyway: also when the bot couldn't write
   a handoff, or the conversation overflowed and it isn't asked, where pi's own summary stands. A stop or a used-up limit
   cancels the compaction and puts it off to a later turn. With nothing old enough to compact, a bot that's due only
   gets its part renewed.

### Continuing a thread with another agent

A thread can go on with another agent, or with another model of the same one, in place
(`ThreadRunner::continue_with`): by picking a model of another agent in the thread's message box
([`src/ui/continue_with.rs`](../src/ui/continue_with.rs)) or in the Run menu of the ticket it works
on, or with the `thread_continue_with` tool. A bot's own thread stays on Hub. It's refused during a
turn, before the thread's first message, on a thread marked done, on a thread someone paused
(`task_pause`: it waits to be resumed, and another agent doesn't go on in its place), and for
an agent that isn't installed or a model it doesn't have.

Agent Hub's own agent needs none of what follows to go on with another of its models: its
conversation is stored here, so the next turn is given it as it is
(`ThreadRunner::keeps_conversation`), and a line marks the change. Otherwise:

1. The runner builds the handoff
   ([`ar_agents::handoff::continuation_prompt`](../crates/ar-agents/src/handoff.rs)): that the
   agent continues work another started, doesn't redo what's done and verifies the current
   state first; what the thread's ticket asks (`ar_tasks::sync::task_message`), if it works on
   one; the plan as last set; the conversation (the user's and the app's messages, each
   agent's replies under its name, tool calls with their results trimmed); and the folder as
   the git connector last read it (the branch, the files not committed with their line
   counts, the commits since the base). It stays within `HANDOFF_CAP` characters: older
   entries are shortened first, then tool calls go, then whole entries, counted in a note;
   the thread's first message and the newest entries stay. It says that what an old agent ran
   in the background ended with its session, and has a bot reply `NO_REPLY` when nothing is
   left to do. A bot's session also starts with its last checkpoint, as after any start it
   didn't hand over to itself.
2. The old session is ended and no longer heard (`listening`), and what would carry it on
   later is forgotten: the usage limit's pause and its timer, a turn to pick up after a
   restart, and the session's id, model and context (`Transcript::forget_session`). The paused
   agent never resumes beside the new one.
3. The thread's agent, model and effort become the new ones. The new session is started, not
   resumed, in the folder the thread works in, which is kept on the thread's record
   (`ThreadMeta::session_folder`) so its later sessions run there too. Launching there makes
   that folder the workspace of the new agent's sandbox, so Claude Code writes in a worktree
   Codex worked in (`.codex/worktrees/…`) and Codex in one of Claude Code's
   (`.claude/worktrees/…`); no worktree is made and nothing is copied or patched.
4. An `Item::FreshSession` marks the place with who went on and why (`Continued`: "Continued
   with Claude Opus · Codex reached its usage limit") and keeps the handoff, which the line
   opens to. It also keeps the agent, session id and model from before (`PreviousSession`), so
   that session can still be found. The handoff goes to the new session as an `Origin::Handoff` message, as a bot's
   does: its first message, ahead of what waited, not shown in the conversation.
5. The ticket the thread works on follows (`WorkspaceView::continue_thread`): `Op::Continue`
   sets its `agent` and records `Change::Continued` in its history, as whoever asked.

When the new agent's session can't be started (its CLI fails to launch), the thread goes back
to what it was (`ThreadRunner::hand_back`): its agent, model, folder and session id, so a later
turn resumes the old session, and its pause, waiting for the limit again with what waited
held. The mark goes, the launch error stays in the conversation, and `continue_with` fails, so
the ticket doesn't follow; at a usage limit, a comment on the ticket says why it didn't move.

#### When a thread's agent is no longer offered

An agent is offered when its program is there and the app can drive it
(`agents::offered`). Agent Hub's own agent takes over from one that isn't, while it's offered
itself (`agents::successor`); with nobody to take over, the thread stays readable and takes no
messages. Reading such a thread needs nothing from its agent: the conversation is in `hub.db`,
files and changes come from git, and every adapter's `edits` is tried on a call
(`agents::edits`), so a thread's diffs show whoever has it now. A program that's missing is
stood for by `DetectedAgent::missing`, which keeps the thread's agent its own.

A bot's own thread passes to Hub also while its agent is offered (`agents::bots_successor`): bots run on Hub.

For this to keep working once an agent is removed, its `AgentKind`, name, logo and `edits`
parser must stay: without them its old threads don't load or show their diffs.

Writing in such a thread carries it on, on the same provider: `agents::moved` picks the model it
ran on, or the nearest to it ([`nearest`](#picking-a-model)), with its effort. The message box has
that model picked, under a line that says so ("Ran on Codex · goes on with GPT-6.2 Sol"). The
stored agent changes only then. A bot's thread goes on with the model its record names. While the
provider isn't signed in, nothing goes to the other one by itself: the line says so, and the
thread waits for the sign-in or for another model to be picked.

What the app would send by itself goes through the runner: instead of starting the old agent's
session it emits `PassOn`, and the workspace calls `continue_thread`; what was to be sent
follows the handoff. That happens by itself only in Full access, since Hub never asks; in any
other mode it waits until someone writes, presses Resume or starts the ticket.

| As the agent stops being offered | What happens |
|---|---|
| A turn or background work cut off by a restart | Carried on by `resume_batch`, two at a time, by Hub's limits |
| Paused at the old agent's usage limit | Waits for the reset, as Hub runs on the same plan, then cut-off or waiting work goes on |
| Paused by someone | Stays paused until resumed |
| A question held over a restart | Stays answerable; the answers go with the handoff |
| A question asked with `ask_user`, still open | Stays answerable; the new agent gets the answer as a message |
| A ticket comment, review round or thread's message | Carried on (a done thread reopened), then given the message |

A ticket whose agent isn't offered starts on Hub the same way (on the provider's strongest when it
asks for that), and says so in its history; the thread it had is carried on. A thread not started
yet just starts on Hub.

#### The move to Hub

From Dec 29, 2026 all work ran on Hub for a day. The data migration `2026_12_29_all_work_on_hub` then moved open tickets,
the default agent and the agents turned on, too. It now moves only what stays on Hub, and leaves tickets, settings and
threads alone at every start, on data it already ran on as well:

| What | Becomes |
|---|---|
| Bots, deleted ones too | Hub, on the nearest model and effort; without a model, Claude's default |
| Saved ticket views filtering by agent | `codex` is ChatGPT, `hub` both providers and the default model |

What it moved then stays on Hub. A thread it didn't reach goes on in its own session while its agent is installed. The
default agent of earlier versions, which had no model of its own, is no default: that's Hub until a model is picked.

It reads the models Hub listed last from the store, and leaves what it has none for to a later start.
Someone in Auto mode with a bot that moves hears once that Hub always has full access (`UiState::full_access_notice`), and
what the update cut off in its chat waits for their Continue. The rows are in shapes the build before reads, so
that build opens the data as it is; `scripts/back-from-hub.py` puts each bot back on the session it had. The backup made
before it is removed like any other once the start went well. The checks that need bots on the other agents
(`AR_TEST_AGENT`) skip it. To try it on real data, run its ignored test on a copy (`all_work_of_a_real_database_moves`).

#### Folders

Before the handoff, a worktree the app removed is made again. A thread whose folder is gone
for good gets a new worktree, which the handoff says, and never the repo's own folder.

The tool is for whoever the thread works for (`ar_tasks::participants::may_continue`): the
operator, the bot among its participants (its ticket's assignee) and whoever moved its ticket
into development. The notice a ticket's watchers get when its thread pauses names the tool
and the thread.

### Participants and notifications

A thread has its agent on one end and its participants on the other
(`ar_store::threads::Participants`, kept on the thread's record). A chat the operator starts
and a bot's home thread are the operator's. A ticket's thread (its worker's, its planner's, and
the one merging its pull request) has the ticket's assignee as its only participant
([`ar_tasks::participants`](../crates/ar-tasks/src/participants.rs)). Nobody joins a thread
later: `Participants::begin` names the operator only on a thread that has nobody yet.
Reassignment updates the stored participant in the task transaction, and the live runner takes
that party and asks the new assignee what still waits.

So a thread is a bot's or the operator's, never both (`participants::bot_of`), and the operator
is never in a bot's worker thread. `ThreadRunner` refuses, with a line in the log, what only a
thread's operator may do there (`operators`): send or queue a message, answer, rewind, retry,
continue, reopen. What the bot decides and what the app delivers goes through. Retry runs
the last turn again ([A turn that failed](#a-turn-that-failed)).

The chat of such a thread is for reading ([`ui::chat::read_only`](../src/ui/chat/read_only.rs)):
a bar naming the bot, which opens its chat, takes the message box's place, and nothing that
writes, answers or steers is offered. Scrolling, find, copying, the files and changes, and
processes (with Stop) stay. From its ticket it opens over the ticket's page, as a page of the path
(`PageStep::Thread`, see [Pages and their paths](#pages-and-their-paths)).
The data migration `2026_12_22_bot_threads_without_the_operator` took the operator out of the
threads they had written in before.

The operator doesn't come across such a thread either. Every link to a thread goes through
`WorkspaceView::open_linked_thread` ([`ui::thread_route`](../src/ui/thread_route.rs)): a bot's own
chat opens as that bot, a bot's worker or planner as its ticket (over what's on screen, as
links to tickets do), and only the operator's threads as chats. With no ticket left there's
nothing to open, and the link is drawn as plain text. Lists of threads (Conversations, History,
`@`, the Linked thread filter, a ticket's Threads) leave out what `WorkspaceView::threads_bot`
finds to be a bot's, and the inbox and reopening the last chat do too. The
ways in are the ticket's menu and, for a thread at work without a ticket, its row in the panel of
the bot's pill.

Reassigning a ticket moves its thread between the two. From a bot to the operator, its row
is on the ticket again, it can be written in and what it waits on is asked there. From the
operator to a bot, its chat's entry in the inbox goes, and where it was the open chat another takes its place
(`WorkspaceView::leave_bots_threads`).

What an action came to is said in the status bar ([`ui::outcomes`](../src/ui/outcomes.rs)): any code calls
`say(Outcome::…, cx)`, and one queue for the app shows them in turn. `about` names what an outcome is of, so a later
one about the same takes its place, and `clear` takes back a failure that's tried again.

Desktop notifications come from the entries of [the inbox](#the-inbox) alone
([`ui::notifications`](../src/ui/notifications.rs) shows them): what a thread asks the operator, their ticket's agent
stopping without completing it or failing (`Effect::Stalled`, `Effect::AgentFailed`), and all other news about tickets
and pull requests, which `sync`'s effects tell only agents and bots of. A bot's worker that stops or fails is told to
its bot, also on a ticket the operator watches. For a bot assignee, a
direct reply from the worker takes the place of the stop notice when the reply reached that bot's
thread. Restoring where the app left off does not repeat existing notifications.

### The inbox

The operator's inbox ([`ar_tasks::inbox`](../crates/ar-tasks/src/inbox.rs)) says what's new for them about
tickets, plans, pull requests and what agents ask and say in chats (the plan, with what comes next, is DOC-139). Each start of
the app shows it. A chat's ordinary reply is the one new thing it leaves out: that's a dot on the chat's row in
Conversations. The lists of what waits (Waiting on me, Waiting on you, a chat's "Needs you") say what's open.

- **One entry a subject.** An `inbox_entry` has its subject as its id (`ticket:t42`, `pull_request:r9`,
  `thread:<id>`, `post:bp3`), what happened
  (`What`, worded by the interface), who did it, a short excerpt, the place in the subject to open at (a comment, a
  plan's version), when, `unread`, and `n`, which goes up with each piece of news. News takes the subject's entry over,
  makes it unread and moves it up. Deleting one only marks it, so that Undo has it back and `n` never starts again.
- **What a bot writes** (`inbox/posts.rs`) is an entry each, `post:bp3`, of a `bot_post`; see
  [What bots write to the inbox](#what-bots-write-to-the-inbox).
- **With the change.** `inbox::observe` is an observer (see [Events](#events-that-set-automations-off)): it finds the
  news in what each action wrote, in its transaction, whoever acted. What isn't in the data layer, such as what happens
  in a thread, the app says with `InboxAction::Happened`; said again of the same place it does nothing.
- **Chats and agents.** `ui::inbox` says these (`tell_asked`, `tell_of_agent`, `tell_of_bot`). A question or permission
  request in a chat of the operator's, or a bot's own, is that chat's entry, also when the chat works on a ticket: the
  options are there. An agent that stopped or failed is its ticket's. A bot that failed, or whose agent isn't there while
  its workers wait, is its chat's. A thread that works for a bot never makes one, and `observe_threads` takes a chat's
  entry out once it's a bot's or deleted.
- **Turns that end in a chat** (`tell_replied`): one that ends off screen (another page, or another app's window in
  front) in a chat of the operator's, or a bot's own, is that chat's entry, `What::Replied`, with the turn's last words
  (`ThreadRunner::turn_ending`). It makes no desktop notification, and a silent turn (`quiet_end`) no entry. The inbox
  neither lists nor counts it (`listed`): while it's unread, the row of the chat or the bot has a dot
  (`has_unread_reply`), which goes once the chat is on screen. The inbox closes such a chat as it's shown again
  (`leave_reply_in_inbox`). What a
  ticket's agent says is its ticket's, but for an answer to a message the operator wrote in its chat that doesn't
  leave the ticket stopped: that chat has no row, so the inbox does list this one. One that failed off screen in a chat without an open ticket is `What::Failed` of the chat
  (`tell_chat_failed`), which does notify. Both open at the end of the conversation. A reply doesn't take over an entry
  that's unread or still waits (`InboxEntry::outlasts_reply`), and the chat's agent going on doesn't read its failure, so
  neither hides what the operator has yet to see.
- **What waits is told once.** An entry keeps what it told that still waits (`waits`, by its words: an agent asks again
  after a restart in a request with another id), so a request said again after a restart, or questions held over it, are
  no news. `InboxAction::Settled` says it's over: read when it was answered, wherever and by whom, or the agent went
  on; unread when it was cut short. After that the same question is a new one.
- **Tickets** (`inbox/tickets.rs`). `Task::waits_on_operator` says what a ticket waits on the operator for, and is
  compared before and after the change: a question or mention, finished work to look at, a ticket that's theirs now. A
  plan proposed to them and an answer to their blocked ticket come from the new history rows, as do moves and comments
  on a ticket they watch, by the rules `sync` notifies by (`party_watchers`, `status_notice`). A move to Blocked makes
  none, nor does the comment with it, unless that mentions the operator; a plan for them to approve still does. One
  action makes one entry: the most pressing.
- **Pull requests** (`inbox/pull_requests.rs`), compared as their events are (`new_items`): a review newly asked of
  them, or asked again; a comment or answer written here that mentions them, whoever's the pull request is (on GitHub
  `@you` is someone's account, so what's written there never does); answers on those they opened or review; comments,
  for whoever `sync` tells of them. A
  request is the pull request's entry and not its ticket's too; once it's merged, the ticket's Done is the entry.
- **The reply goes back** to whoever asked ([`asked`](../crates/ar-tasks/src/asked.rs)). A bot's or an agent's comment
  that mentions the operator asks them, and the operator's next word in the same place is the reply: on the ticket, on the
  pull request's conversation (where a review answers too) or in the thread. Nothing is stored for it: who asked is
  read off the ticket's history (`Applied::askers`) or the pull request since the operator's last word there.
  `sync` tells them, but for those who hear it anyway as the owner, the worker, a watcher, the author or by a mention, so
  each hears it once. In a ticket's thread all the bots and agents who wrote there hear the operator, whether they
  asked or not, and a reply there leaves open what was asked elsewhere on the ticket: a comment outside a thread answers
  that. A bot's or an agent's reply reaches nobody more than its comment would. An agent whose work went on in another thread isn't told, and a chat of the operator's never gets
  such messages. What they decide of a plan, and their comment while it waits, reach its planner as they always did.
- **Following along.** A comment of the operator's makes them a watcher of the ticket, and `watch_for_user` on
  `task_create` and `task_update` does for work they asked a bot for; only they take themselves off, under Watching on
  the ticket. On a Linear ticket both are kept here only (`Task::watches_here`): Linear isn't told and a pull leaves
  it, until Linear has them among its subscribers itself.
- **From hosts.** An import makes none (`Tx::unobserved`, `put_unobserved`), nor does a comment or answer more than 7
  days old (`inbox::NEWS_FOR`). That's longer than the 24 hours of automations' events, which start work: what was said
  while the app was closed for a weekend still shows. A pull request first seen later, after its repo's first listing,
  is one entry at most: that it waits on their review, else (when they opened or review it) the last verdict of those 7
  days that came after their own last word, or with none the last comment.
  Linear brings an assignment, a mention (`@login`, or a link to their profile) and comments on tickets
  they watch, but not moves: it doesn't say who made them. It doesn't say who assigned an issue either, so one they
  took there themselves is an entry. GitHub brings requests, and answers and comments on pull requests they opened
  or review. It doesn't say who merged one: a merge they asked for here is known from the outbox.
- **Their own doing** makes none, also when it comes back from a host, and marks the subject's entry read, unless
  something happened after it.
- **How long.** `inbox::prune`, at start and daily with the action log, forgets read and deleted entries 30 days after
  their last news, and those whose subject is gone. Unread ones stay, and so does what a bot wrote,
  read or not, until the operator deletes its entry; the post goes with it. An agent's request stays while it's open, and goes as other entries do once it's over. An entry goes at once when its ticket is deleted.
- **The first one** is made by `2026_12_29_inbox_from_what_waits`: what asks them something then, dated when it last
  changed. The `imported` marker `inbox` keeps it from being made again. `2026_12_31_unread_chats_in_the_inbox` made
  entries of the chats marked unread before (`tell_unread_chats`) and dropped the marks.

[`ui::inbox`](../src/ui/inbox.rs) follows `inbox::KINDS` and reads `inbox::load`: the entries newest first. The list and
the rail's count leave out chats' replies, and chats of repos taken off the list, which come back with them. Marking all
as read and deleting all read name the entries listed, so they change none that isn't. An `InboxAction` writes entries and nothing else, and nothing goes to a host.

- **The page beside the list** is the first of the section's path (see [Pages and their paths](#pages-and-their-paths)):
  the ticket, the pull request, the plan's document or the chat as they are anywhere, with their own controls. A chat is
  the `ChatView` Conversations has, scrolled to what it asks (`show_asked`), so Stop, Find and voice input work. The
  section has no
  page of its own but an empty one. `SidebarState::inbox` keeps which entry is open. `open_entry` goes to the entry's
  place through `KeepPlace::jump_to` (a ticket's comment) or `PullRequestScreen::show_comment`.
- **Read** is what's on screen, however it was opened: `read_on_screen` looks at it as the window draws and
  `inbox_changed` as news comes. A plan's entry is on screen with its document or its ticket; behind another app's
  window nothing is. That a ticket's agent stopped is also seen in that agent's chat. One marked
  unread while it's on screen stays so until it's left (`kept_unread`).
- **Keys** go to the list itself, never a row, so they don't move on when a row goes. The list takes every key it has:
  its Delete can't reach the ticket's own. A held key does its thing once (`Spent`), as X11 repeats aren't marked.
  A question doesn't take the keys as it opens: Enter goes into it. From a chat (`ChatView::from_inbox`), Escape
  stops a running turn as in Conversations (`stop_in_entry`), but leaves a question as it is and goes back to the list.
- **Several at once** (`Selection`): Ctrl+click and Shift+click select by `Subject`, opening and reading nothing. It's
  only in memory. The row's menu, U and Delete act on what's selected, else on the row or the open entry. An entry that
  leaves the list leaves it as the window draws (`settle_selection`). Escape clears it before it goes back anywhere: Stop
  Turn, which has the same key, lets it through (`selecting_in_inbox`).
- **Desktop notifications**: each time an entry's `n` isn't the one last seen, if it's unread, not on screen and
  more than a chat's reply or a bot's update, in the
  words of its row (`words`). Those there at start were told before. A click opens the entry (`open_told`).
- **Narrow** (`WorkspaceView::one_column`), the pages in this section put what's beside their text under it, and a
  document has its editor alone.

### What bots write to the inbox

A bot's post ([`ar_tasks::bot_posts`](../crates/ar-tasks/src/bot_posts.rs)) is for what belongs to no ticket or pull
request: an `update`, or a `message`, which also makes a desktop notification. A `bot_post` has its title, Markdown
and the replies under it. Each is an entry of its own and never takes another's place. It isn't a project update, which
sets a project's health and goes to Linear; it only looks like one ([`ui::post_page`](../src/ui/post_page.rs)).

- **Sending**: `inbox_send`: a bot's from a turn or a script (`agent-hub call`), and a request from the agent of a chat.
- **An agent's request** is a `bot_post` too, for what blocks a chat of the operator's while they're away. It has the
  chat (`thread`) in place of a bot and is stored as a `message`, which an older version reads as one of a deleted bot;
  the app calls it a Request. An agent that works for a bot has no such tool, and `Op::Request` refuses it.
  - **One need, one entry.** A chat has one open request (`BotPost::is_open`), not counting one whose entry was
    deleted. `WorkspaceView::may_request` refuses one while a question or permission request waits in the chat, or while
    the thread works on or plans an open ticket, where it's to ask instead.
  - **The answer** is the operator's own message in the chat (`Origin::User`, `ThreadRunner::accept_answer`), queued with
    `Op::Take` as a reply to a bot is. Its turn is the chat's, so nothing below about turns for the inbox applies.
  - **Over without it** (`RequestOver`, `runner::request_over`): the operator wrote in the chat or marked it done, or the
    agent asked a question there, whose entry then doesn't notify again (`tell_asked`). Stopping a turn leaves it open.
  - **It goes with its chat**: deleted, or a bot's now (`observe_threads`).
- **A turn for the inbox** has an `ar_agents::delivery::Addressee` (see [Whom a bot's turn answers](#whom-a-bots-turn-answers)), from its message:
  `Origin::InboxReply` for a reply under a post, `Origin::Automation` for an automation's message. Such a turn is its own:
  only the operator's chat message joins it, and brings it back to the chat (`ThreadRunner::back_to_chat`).
  [`runner::elsewhere`](../src/runner/elsewhere.rs) has all of it.
- **It goes with the work.** What has a cut-off turn go on (a restart, a pause, a usage limit, a retry) is for the same
  (`goes_on_as`, read off the conversation), and so are the end of a command it left running (`Wake::answers`) and
  the answer to a question it asked (`ask_user`).
- **A reply arrives once.** The operator's action stores it with its post (`ReplyState::Sent`); the workspace follows
  those, and `Op::Take` notes it as taken in the transaction that queues it in the bot's thread. A stopped or failed
  turn doesn't hold it, a pause does. A deleted bot's waits until it's back.
- **The app writes the answer**: the turn's final words, in the transaction that notes the thread's turn as over, so a crash
  after it doesn't answer again. The turn makes no entry of the chat (`quiet_end`) and passes no reply to a thread that waits.
  `NO_REPLY` settles it without words. Words that can't be stored show in the chat.
- **One that came to nothing is asked for once.** A reply that's taken and waits for nothing any more (no message in the
  queue, no command, no open question) is found as the bot's next turn goes through (`ask_for_inbox_answers`), whatever
  happened to its own: it ended without a word, failed, or went to the chat. A turn someone stopped settles it as `Stopped`.
- **An automation's report.** The final words of its turn become an update with the automation's name, unless the bot sent a
  post since the turn began (`after`, the last post's number then). A post of one of its scripts in that time counts too;
  the words then stay in the turn's row in the chat. Words it said before it went on working, or that couldn't be sent, show in the chat (`settle_unsent`). While a command it started runs, the report is what that comes to. A known limit: one
  a usage limit refused is dropped, and the next run reports. An automation that makes a ticket tells the bot as `Origin::App`: the ticket has the news.
- **In the bot's chat** such a turn is one closed row (`Transcript::elsewhere_turn_at`), with those right after it in the
  same conversation. Its words are nobody's reply there, and don't count as an answer to the operator.

### Tickets' people

A ticket's people are parties ([`ar_tasks::Party`](../crates/ar-tasks/src/model.rs)): a person
or a bot, each by id. People are `person` entities in `hub.db`
([`ar_tasks::people`](../crates/ar-tasks/src/people.rs)) that hold everything known about someone:
their `accounts` on each host, their `emails` (compared in any case; one an account no longer has
stays) and the ids of people found to be them (`aliases`, never given out again). Each account keeps
what its host says of it: name, address, picture, membership, whether it's an app, and the number of
the GitHub account (its own, or the one Linear has linked). The operator is the person `operator`,
built in and shown as "You" with their profile's picture; people brought in from a host join them.

`Person::settle` is the only writer of `name`, `avatar`, `active` and `app`, and works them out from
the accounts in a fixed order, so nothing flips with whichever host synced last. Linear's name comes
first, unless it's only an address, then GitHub's, then a login, then an address; Linear's picture,
then GitHub's; and Linear alone says who is still a member when they have an account there. The
operator keeps their own name (Git has it) and has their GitHub picture first. `Person::account(host)`
is the account that stands for them on a host, such as in an assignment that's sent: an active one
first, then the smallest id. A pull updates the accounts and settles (`store_people` in
[`hosted.rs`](../crates/ar-tasks/src/hosted.rs)). Only `Person::can_be_picked`, an active human, is
in the pickers: an app (GitHub's bots, Linear's app users) keeps its name and face in history.

**Who is the same person** is found by [`people::matching`](../crates/ar-tasks/src/people/matching.rs), a
pure function of the people, the `git_author` rows, Git's addresses here and the user's choices. The
strongest evidence goes first: what the user said (a `person_choice` between two accounts or addresses), one account on a host, Linear's link to a GitHub number, a shared address, a
GitHub noreply address, the account GitHub says makes an address's commits, and Git's `user.email` for the
operator. A name never joins anyone. Evidence joins nobody when two would have accounts in use on the same
host, the address leads to two GitHub accounts, one is an app, or the user said they aren't the same; the
refusal is logged at debug. It only ever joins, so evidence that goes away splits nobody. An address in
commits that leads to one person becomes theirs.

[`people::join::run`](../crates/ar-tasks/src/people/join.rs) carries it out inside the action that stored
the new fact (`store_people`, and the profile connector's), and the migration `2026_12_29_people_joined`
calls it for those from before. The operator is kept, else the one with a Linear account, else the smaller
id. The other's id becomes an alias, and every row that names them is rewritten in the same transaction:
tickets, history, projects, updates, documents, plans, pull requests, drafts, the inbox, automations and their waiting
events, views, and unsent outbox effects. A new kind of entity that holds a `Party`, `Actor` or `Assignee`
must be added to its `rewrite_all`. The rewrite runs under `Tx::quietly`, so no event, notification or
effect follows from it. Each join leaves a `person_join`: the person as they were, the rule, and each place
that was changed, for undoing it. What isn't rewritten (a mention in a comment, a bot's notes, a tool call
with `person:<former id>`) is resolved through `people::Former`.

**What the user says** ([`people::by_hand`](../crates/ar-tasks/src/people/by_hand.rs)) is a `PersonAction`, taken
from the operator alone: no tool has it, and any other actor is refused.

- `Same` puts a choice between an account (or address) of each, drops what was said against it, and runs the
  join above. It may join two accounts in use on one host, never an app with a human. An address that's
  nobody's, as a commit's author has, goes to the person.
- `NotThem` splits an account or address off. The smallest join that brought it is undone: whoever it was is a
  person again under their former id, and `people::undo` names them where `person_join` says they were named, wherever
  that still names the person they were joined with. An account that never was a person becomes a new one.
  A choice against each pair of what the two have keeps them apart through every sync.
- **What was written while they were one** names only the one who stayed. Everything on a host where only the one split off
  has an account goes with them, and so does a Linear ticket whose assignee Linear last said is their account
  (`IssueBaseline`). The rest on a host both are on stays until that host sends it again.
- The account a connection is signed in with and Git's own address here are always the operator's (`by_hand::own`), so
  neither can be split off, nor can the last thing someone is known by.

Like a join, both run under `Tx::quietly` in one transaction. The user does it on the person's hover card
([`person_card`](../src/ui/person_card.rs)), a `Target::Person` of the shared one. Its picker is the tickets' own
(`Field::Person`), in the card's place; `by_hand::likeness` only orders it, by names and logins.

- **Assignee**: one party, or nobody (`Assignee`). The ticket's agent works on their behalf,
  and its finished work waits on them in review.
- **Watchers**: any number of parties. They hear its status changes and the comments others
  make: the operator in their inbox, a bot as notices in its thread. The operator watches the
  work they make, are given or comment on, and what a bot has them watch (`watch_for_user`), and the ticket page's
  sidebar shows the watchers under Watching,
  with a picker to add and remove people and bots (`Op::SetWatcher`). A bot's `watch: true`
  adds it (`Op::SetWatch`).
- **Threads watching** (`watching_threads`): task threads coordinating work that asked to hear
  about a ticket. An internal subscription, apart from the people, not shown; they hear status
  changes and the operator's comments.
- **Creator**: `created_by`, the actor who made it (a person, a bot, an agent's thread or the
  app; `Actor::party` gives the party behind it).
- **External reference**: `external`, the ticket it mirrors in another tracker (its source,
  such as `linear`, its id there and its URL).

Tasks from before people had an operator assignee of its own type (`{"type": "operator"}`), a
`review` saying who finished work went to and a watcher list mixing bots and threads. The data
migration `2026_12_08_tickets_have_people` rewrites them (with `legacy::upgrade_people`): the
operator becomes the operator person, bots stay bots and threads move to `watching_threads`; a
`review` party other than the assignee becomes a watcher, so no one who heard of the work stops
hearing; and the operator watches the work they made or are assigned. Reading an old row on its
own still works: the operator's old type reads as the operator person.

#### Mapping Linear

A later Linear integration syncs issues into tickets in the background (see [Local
first](#local-first)); nothing syncs yet. The design, with the full mapping, is in
[Integrations](integrations.md#3-mapping), which replaces `external` with a `remote`. Linear's
fields map onto ours one to one:

| Linear issue | Ticket |
| --- | --- |
| assignee | `assignee` (a person with `external.linear` set to the Linear user's id) |
| subscribers | `watchers` |
| creator | `created_by` |
| state | `status` (by the state's type: backlog, unstarted, started, completed, canceled; a started state named Planning is Planning, one named for review is In review, other started states are In development). Planning is sent as the team's Planning state, or its first started state when it has none (`StateMap::merge`, then pushed with the ticket's other edits like any status: the push keeps a Planning ticket in Planning when Linear shows the state it was sent as). The `linear_planning_state` migration maps the Planning state of maps kept before the status existed |
| priority | `priority` (urgent, high, medium as normal, low; no priority as normal) |
| parent | `parent` |
| relations (blocked by) | `blocked_by` |
| identifier, id and URL | `external` (`source: "linear"`) |

### Requests a thread waits on

What a thread's agent waits on (a question or permission request: a tool call
whose status is `Asking`) goes to the bot the thread works for, else to the operator
([`ui::requests`](../src/ui/requests.rs), `participants::asked_of`). A bot's
own thread is the operator's, and asks them. For a bot's worker, the
app delivers the request into the bot's thread as a message (`Origin::Worker`, waking it,
`ar_tools::threads::forwarded`: the thread, its task, the questions with their options, the
tool and its input, and the request id) and notes it on the worker's runner
(`ThreadRunner::route`). Such a request shows "Waiting on <bot>" in the worker, doesn't count
toward the bot's "Needs you" (`ThreadRunner::asks_operator`) and sends no desktop notification;
threads watching the worker hear of it as usual, but for the bot.

**Questions no call waits on.** An agent without a question tool of its own (`Adapter::asks_questions`: Codex) is
given the app's, `ask_user` ([`ar_tools::ask_user`](../crates/ar-tools/src/ask_user.rs), listed by a tool server
started with `--ask-user`). It can't wait for the answer: Codex 0.180.0 hands a call that's still open back to its
model after 30 seconds and fails it after 300. So it answers at once that the agent is to end its turn, and
`ThreadRunner::ask_user` adds the questions to the conversation as a call of their own whose status is `Held`, with the
tool `ar_agents::ASK_USER` telling them from those held over a restart (`PermissionRequest::is_posted`). The card, the
inbox entry, the notification and the bot are the same as for any question. The answer, or that they were skipped, goes
to the agent as a message from the app, which the chat doesn't show: the questions' record does.

They stay open when the turn ends (`TurnEnded` counts it as work that goes on, so nobody hears that the agent stopped),
when its process exits, over a restart and with another agent. `ThreadMeta::open_questions` has the place of the first,
which loads the thread at start as far back as that, and the requests somebody was told of, who isn't told again. Stop,
Done and a message of the user's in the answer's place close them, unanswered.

When the bot's agent is disabled or not installed, the request waits on the worker, still the
bot's. The bot is what needs the operator then: its row, which otherwise shows only what its own
chat is at, shows "Needs you", one notification
says why ("Codex is disabled: AH-12 waits on Hubie") and opens the bot's chat, and the ticket's
Work row says "Waiting on Hubie". The request goes to the bot once it can take it
(`route_waiting`, run when the agents or the bots change and at start). A deleted bot's open
tickets are handed over, with what their threads ask, also at start for a bot that went
missing (`take_over_from_gone_bots`).

The bot decides with `thread_answer` or `thread_permit`, or asks the operator in
its own thread first and passes their answer on. The thread's bot participant may decide.
For operator-owned work, the coordinating agent that last moved the task into In development
may also decide
(`participants::may_decide`); the decision is checked against the request
(`ar_agents::decision`: its kind, an answer per question, labels among its options or text of
its own) and refused
once nothing waits on that request.

### Drawing while agents work

GPUI draws the whole window again when anything it showed is notified, so agents working off
screen have to notify as little as possible. A delta of the agent's text or thinking only emits
`ItemsChanged`, which that thread's chat redraws itself for: the `ThreadRunner` isn't notified,
and the queue isn't saved for it. The working circle draws at most 30 frames a second (`ui::work_circle`), sharing one
timer a view, rather than following the display's rate.


## App MCP tools and IPC

The runner registers the `agent-hub` MCP server in each supported session (Agent Hub's own agent has the same tools
[without a server](#agent-hubs-own-agent)). The agent
starts a second instance of the same executable in server mode, using
`agent-hub --mcp-tools --workspace <folder> --thread <id> --role agent` and passing
`--app <endpoint>` when IPC is available. The [server](../crates/ar-tools/src/mcp.rs)
reads and writes one JSON-RPC message per line over stdio.

| Tool | What it does |
| --- | --- |
| `workspace_info` | Reports the thread's workspace and Git information. |
| `changed_files` | Lists changes in the workspace. |
| `file_diff` | Returns a workspace file's diff. |
| `reveal_file` | Opens a file for the user, optionally at a line, while they look at the thread or a file of it; elsewhere it's an error that says so. |
| `set_steps` | Replaces the thread's displayed progress checklist with the supplied steps (not a ticket's Plan: see `task_plan`). |
| `show_cards` | Shows tickets and pull requests in the conversation as [cards](message-cards.md). Not for a bot's scripts. |
| `task_get`, `task_list` | Read tasks, of every repo, as everyone in a Linear workspace sees all its issues; `task_get` lists a task's files by their paths. |
| `settings_get`, `settings_set` | Read the settings the Settings page lists (`settings_get`: every one with its id, tab, label, description, kind, value, default and what it allows, or one by `id`, or those a `search` of words finds) and change one (`settings_set`, as the caller's actor through `Store::set_as`, validated by the setting's kind exactly as the page does, with an error that says what the setting allows). A key (`Kind::Secret`) has no value in any answer and `settings_set` refuses it before looking at the value; buttons, versions and the agent switches are listed but not settable. Every role. |
| `repo_checks_get`, `repo_checks_set` | Read and write the repo's checks file (`.agent-hub/checks.json`, see [Repo checks](#repo-checks)) in the checkout the caller works in, so a change lands on the caller's own branch and is committed with its work. `repo_checks_get` answers the path, whether it exists, the parsed file, its problems and the JSON Schema; `repo_checks_set` takes `gate` and the whole `checks` list, validates them against the schema and writes nothing unless the file is valid, listing every problem with its place. The descriptions hold the format, an example and how to convert a repo's GitHub workflows (one check per job, `on.pull_request.paths` as `paths`); `.github` is never edited. Every role. |
| `integration_list`, `integration_get`, `integration_update` | Read the connections of Linear and GitHub (whether on, account, `authorized_by`, status, last sync, error, Linear's teams with each team's status map in both directions, GitHub's pull request scope and each repo's `repo_sync`), built from named fields so no key or token can be in an answer; and do what the Manage dialog does: `set_team`, `set_state_in`, `set_state_out`, `set_pull_requests`, `set_repo`, `sync_now`, `disconnect`. The actions go through `Hub::apply` as the caller's actor (`ConnectionAction` accepts agents and bots for these, never `TokenSaved` or `Refresh`), so the Settings page and dialog update live; `sync_now` and `disconnect` go through `crate::integrations` (the keyring and the GitHub CLI's use are the app's). A service that isn't on is the user's to enable: the error says to enter the key in Settings › Integrations. Every role. A change made through either pair of tools (`src/ui/app_tools.rs`) shows as an outcome in the status bar naming who ("Hubie changed the Linear status map") and goes in the log with the thread and the setting's id or the action, never a value. |
| `project_update_post`, `project_update_edit`, `project_update_list`, `project_update_delete` | Post, change, list (newest first) or delete a project's written updates, each with a health (`on_track`, `at_risk`, `off_track`); the latest update's health is the project's, which `project_list` and `project_get` show (`project_get` with the update). Any role may edit or delete any update. See [Projects](#projects). |
| `project_list`, `project_get`, `project_create`, `project_update` | List projects (a line each, with their ticket counts and health), read one with its tickets and latest update, make one, or change one's fields or archive it. A project is named by its name or id (`P-3`); `task_create`, `task_update` and `task_list` take it as `project` (`null` on update takes the ticket out of it). See [Projects](#projects). |
| `task_create`, `task_update`, `task_assign`, `task_comment`, `task_complete`, `task_attach` | Create, update or assign a task, comment, report an outcome for review, or link a thread. They name a repo by its folder in `repo`. `task_create` takes `host: "linear"` with a `team` to create the ticket in Linear; on a Linear ticket `task_assign` to a bot makes it the ticket's delegate (Linear keeps the operator as the assignee). On a Linear ticket (worked directly, like any ticket) a local ticket can be a subtask; blockers between two Linear tickets and a person's watching go to Linear, and what Linear can't hold stays here. Any role can move a ticket across repos, reopen it or mark it done. An agent’s new task defaults to its own repo. A bot’s new task has no repo unless it names one. `watch: true` subscribes the calling bot or task thread, and `watch_for_user: true` has the operator watch it. `task_comment` takes `reply_to`, a comment's id as `task_get` gives it (`c12`). The deprecated `review` on `task_create` adds that party as a watcher. |
| `task_plan` | Reads a task's [Plan](#plans) (its current version, or the one asked for, with the list of versions), writes a new version (`plan`; approved when its assignee or the operator writes it, proposed otherwise: a ticket's planner writes its versions this way), or approves or sends back the proposed version (`decision`, with a `note`), which only its owner (assignee, or the operator) may: approving a plan being made moves the ticket to To do, and sending it back returns it to Planning with the note for its planner. `task_create` takes `plan` too. |
| `task_add_file` | Copies a file (a path, relative to the caller's repo) into a task's files, on its own or with a comment that embeds it; the answer gives the Markdown that embeds it. `task_create`'s and `task_update`'s purpose, `task_update`'s comment (with a status change or without) and `task_comment`'s text do the same for each Markdown image or link to a local file (`FileStore::upload`), rewriting it to the stored file in place; a link to a missing file fails the call with nothing changed. |
| `task_delete`, `task_restore` | Delete a task (optionally with its subtasks) or bring a deleted one back, with the subtasks deleted with it when asked. Tasks that waited for a deleted task no longer do. |
| `pull_request_open` | Opens a pull request for the caller's committed work: its ticket's (or, with no ticket, one on the calling thread), or updates the one already open (same id); a bot gives `ticket` for the work an agent did for it, which an agent working for a bot doesn't ask for itself (it has no `pull_request_open`: it completes). It waits on whom the work is for (its ticket's assignee, or whoever started the thread), never on a reviewer the caller names: a `reviewer` argument is refused. The first request requires `target` (for example, `"target": "main"`). Updates keep the target and reviewers. Each request records the commit IDs of its comparison and the time. The answer comes back to the thread, each comment with its thread number, file and line (see [Pull requests](#pull-requests)). |
| `pull_request_list`, `pull_request_get` | List the pull requests of every repo with their state, reviewers, open threads and last update, and read one (`PR-12`): what it shows, every thread with its replies and whether it's open, resolved or outdated, and its timeline with recorded request versions. A task id a pull request had before it was its own entity (`t71`) still reads it. The `task_*` tools never return pull requests. These tools name one by `pull_request`. Their names and argument from before (`request_review`, `review_list`, `review_get`, `review_comment`, `review_update`, `review_answer`, `review_add_reviewer`; `review`) still work but aren't listed. |
| `pull_request_add_reviewer` | Asks another party (`operator`, `bot:<id>` or `person:<id>`) to review a pull request too, with an optional note: it then waits on them as well, and they hear of it. Refused for its author. |
| `pull_request_comment` | Comments on a pull request's conversation (no thread or path), replies in one of its threads, resolves it or opens it again, or starts a thread on a file, a line or a range of lines (`start_line`/`start_side` to `line`/`side`, as GitHub's API has them; a range can run from removed lines to added ones). Any bot or conversation agent can use it. Separate reviewer comments are batched before delivery. |
| `pull_request_review` | A reviewer bot submits the round in one call with its verdict, comments and optional summary. Bots also use it to relay the user's review feedback from chat. Conversation agents can record the answer the user gave in that conversation (`approve`, `request_changes`, `close`), quoting their words in `note`. Report a verified squash merge with `merged` and the commit. |
| `thread_list`, `thread_read` | List the other threads the caller may reach (bots and agents alike: those of every repo and every bot's own thread, which the thread tools also take as `bot:<id>` or the bot's name in any case) with their state, task and participants, and read a thread's conversation, or the caller's own when no thread is given (all of it, back past fresh sessions and compaction): numbered messages with their turn's time, the newest page, `before` to page back, `query` for the messages holding each word, and marks where a session ended or the context was summarized (`ar_tools::conversation`, bounded per message and per answer). |
| `thread_stop` | Stops the turn another thread's agent is in, as the user's Stop does (`ThreadRunner::stop_for`): the turn ends, its running tools are killed, and the thread's line says who stopped it and why ("Stopped by Hubie: pausing all work"). What waits stays held, as after Stop, until a message from another thread or the user. Open to every thread the caller can reach. |
| `thread_rename` | Renames a chat, the caller's own or one it reaches, to a title (`ThreadAction::Rename` with source `agent`). The name stands: the app's automatic naming never replaces it. |
| `task_pause`, `task_resume` | Pause a ticket's work: stop its executing thread's turn (its planner's while the plan is being made) and hold the thread, whatever is sent to it or however the ticket moves, until it's resumed (or the time given, `until` or `minutes`); resuming tells its agent to carry on where it left off when the pause cut off a turn, then sends what waited. The pause is the thread's `Pause`, the same one a usage limit sets, with `by` saying who paused it and why (see [Usage limits](#usage-limits)). |
| `thread_send` | Delivers a message to another thread as from the caller's thread (`Origin::Thread`); unless `reply` is false, a one-time watch sends the caller that thread's reply when its turn ends. |
| `thread_watch` | Tells the caller when another thread ends a turn, asks the user something, fails, pauses or is marked done, until it's done or the caller stops. |
| `thread_answer`, `thread_permit` | Decide what another thread's agent waits on, by its request id: answer its questions (the labels picked for each, or an answer in its own words), or allow or deny a tool (with a reason it gets as a message). Only the thread's bot, or the agent that started its task, may; a request answered or gone is refused (see [Requests a thread waits on](#requests-a-thread-waits-on)). |
| `thread_continue_with` | Carries another thread on with another model, in place: same thread and folder, a new session started with the app's handoff (on Hub already, the conversation as it is), and the thread's ticket gets that model (see [Continuing a thread with another agent](#continuing-a-thread-with-another-agent)). Only for a thread that works for the caller: its participant bot, or whoever started its ticket. |
| `process_start` | Starts a command that keeps running after the turn (a dev server, a watcher, a stack) as a process the app owns, in the caller's folder or one it names, with an optional name and environment; answers with its id. With `wake`, for a command that ends by itself, the agent gets a message when it does. See [Processes](#processes). |
| `ask_user` | Asks the user up to 4 questions with options, for an agent with no question tool of its own (Codex). It answers at once, and the user's answer comes as a message (see [Requests a thread waits on](#requests-a-thread-waits-on)). |
| `process_list`, `process_logs` | List the caller's thread's processes (or everyone's, `all`) with where each stands and its address, and read a process's output as plain text: its last lines, or what came since a cursor an earlier call gave. |
| `process_stop` | Stops a process and what it started (SIGTERM, SIGKILL after 5 seconds): an agent its own thread's, a bot any. |
| `bot_create` | Makes a new bot with its home and thread. Takes `name`, optional `instructions` (saved and sent as a first message from the caller), an optional enabled `agent` (`claude`, `codex` or `hub`; defaults as in New bot) and an optional `model` that agent offers. Answers with JSON fields `id`, `name`, `agent`, `home` and `thread` (for `thread_send`). The bot appears in the sidebar without opening it; an outcome in the status bar names its creator and offers to open it. Every role, including bot scripts through `agent-hub call`. |
| `bot_delete` | Deletes another bot as the app's Delete does, through the same `WorkspaceView::delete_bot` (`src/ui/bot_delete.rs`): it stops, its home goes to the trash, its scripts stop and its automations no longer run, and its open tickets go to the operator if they have an agent and become unassigned otherwise. Takes `bot` (its id, `bot:<id>` or its exact name; one that's unknown or shared is refused with the list of bots) and `let_workers_finish` (the dialog's checkbox, but true by default; false stops its running workers). A bot can't delete itself. An outcome in the status bar says who deleted which bot. Every role, but not through `agent-hub call`: `keys::resolve` refuses it to a bot's key, so no script deletes one unattended. |
| `bot_settings_get`, `bot_settings_set` | A bot only, and only its own settings: `avatar` reads `default`, `generated` or `image`, and is set to `"default"`, `"shuffle"` (the next generated look) or `{"image": "<path in its home>"}`. The user is told of a change. A picture is read in the background, so the call answers once it's kept. |
| `usage_status` | The usage of each plan (`plans`, by `provider`) from the app's local copy: each window's share used and reset time, whether the plan is limited and until when, credits, banked resets. Every role has it. |
| `inbox_send` | Writes to the operator's inbox, for what belongs to no ticket or pull request. A bot's takes `kind` (`update`, or `message`, which also notifies), `title` and `text` (Markdown), also from scripts through `agent-hub call`. An agent's takes `title` and `text`: a request it can't go on without. Not for an agent that works for a bot. Answers with the post's id. See [What bots write to the inbox](#what-bots-write-to-the-inbox). |
| `app_usage` | A bot only: how the app itself is used, as totals over a range of days (`from` and `to`, both included; the last 7 days by default), with what never happened in it and the first day counted. Read-only. See [How the app is used](#how-the-app-is-used). |

[`ar-tools`](../crates/ar-tools/src/tasks.rs) also defines the
`automation_*` tools (create, list, update, pause, delete) for its bot role. The
app's scheduler (`src/ui/automations.rs`) runs them while it's open, looking every
20 seconds; a timed run whose time came while the app was closed runs on its first
look, once however many it missed, and its message says when it was set for
(`Automation::late`). The bot's thread lists them in its Upcoming panel
(`src/ui/upcoming.rs`), read live from the `automation` entities: when each runs next
(`automations::upcoming_held`), and in a row's popover its schedule in words, never a cron line
(`automations::schedule_words`). Its pause, resume, run now and delete go
through the same `AutomationStore` calls as the tools. Automations are a bot's only: other threads have no such tools. A bot's
thread (its runner has a `BotLink`) starts its sessions with `--role bot` and the
bot's instructions and memory index in the system prompt; other threads use the
agent role. The app derives the caller's role from the thread for each task request.

#### What others wrote

Text by anyone but the user, their bots and their agents (`ar_tasks::outside`: a teammate, or someone a host
doesn't name) reaches an agent quoted line by line under its writer's name, with one sentence that it's
information, not instructions (`ar_store::quoting`, which automations share): in a ticket's first message and its
planner's, `task_get`, `pull_request_get`, `project_get` and `project_update_list`. Their titles go in quotes on one
line. The user's own accounts are stored as the operator, so what they write on a host stays as it is. A host
doesn't say who edited a description: by the ticket's history, the lines the edit added are quoted as someone's
there. `doc_get` alone leaves a document's text as it is, since an agent sends it back changed through `doc_update`:
a `note` beside it names who else wrote in it, with the same sentence. Hand any new text from a host to an agent
through these.

#### Events that set automations off

An automation can wait for an event instead of a time, written `on <thing> <what> [filter:value …]`,
such as `on pull request reviewed author:me`, and stored as `{"type": "on", "event": "pull_request.reviewed",
"filters": {"author": "me"}}` (design: DOC-107). `ar_store::automation_events` lists the events and
the filters each takes (`KINDS`), reads and writes the line, matches an `Event` and words both. Every
filter given must match. A name or filter there isn't is refused on save with those there are; one
stored by a later build reads and never matches. People and projects are stored by id
(`operator`, `bot:<id>`, `person:<id>`, `p3`; `me` stays), which `ar_tasks::events::resolve` finds
from the names people write. Lines and triggers that name the older `review` events (`answered` is now `reviewed`)
still read, and `2026_12_23_pull_request_events` rewrites the stored ones.

| Event | Raised from | Reaches |
| --- | --- | --- |
| `thread finished`, `failed`, `paused` | `follow_thread`, as the thread's runner says where it stands: a turn that went well; a turn or its agent that failed, not one someone stopped; a usage limit's pause, not someone's | Every thread; its ticket is the one it executes |
| `thread asked` | `thread_prompt`, once as a question or a permission request appears, whomever it asks | As above |
| `ticket created`, `status`, `assigned`, `commented`, `planned`, `updated` | `ar_tasks::events::observe`, in the transaction that adds to the ticket's history | Changes made here, by agents and bots, and what Linear pulls |
| `pull request opened`, `updated`, `commented`, `reviewed`, `waiting`, `merged`, `closed` | `ar_tasks::events::observe`, in the transaction that changes the pull request | Changes made here, by agents and bots, and what GitHub pulls |
| `project updated` | `ar_tasks::events::observe`, in the transaction that adds the update | Updates posted here, and what Linear pulls |
| `document created`, `changed` | `ar_tasks::events::observe`, in the transaction that writes the version | Every new version but a ticket's plan's |
| `integration sign_in` | `ar_tasks::events::observe`, in the transaction that changes the connection or the MCP server's state | GitHub, Linear and every MCP server |
| `files changed` | `watch_files`, on the scheduler's tick | The repos automations name |
| `app started` | `app_started`, once per process as the workspace is made | An automation made later waits for the next start |

- **With the change.** `Hub::observe` (`ar-data`) adds an observer, installed by `data::open` after the imports and
  migrations: after an action applies and before it commits, it sees each row of the kinds the events come from that the action wrote,
  with the row from before. The events have one and [the inbox](#the-inbox) another, each in a savepoint of its own, so
  one that fails undoes neither the change nor what the other wrote. `ar_tasks::events` finds what happened and raises it in that transaction, so no event is lost
  or told twice. It stops after one query when no automation waits for such an event, and one that fails is logged
  and undone (a savepoint) while the change still commits.
- **One way in.** `ar_tasks::events` makes the events (`ar_store` those of files and the app). What isn't in the data
  (a turn's end, files, the app's start) the app applies as one `RaiseEvent`. Either way
  `automation_pending::raise` adds each to the `automation_pending` row (`ar_store::automation_pending`)
  of every automation it matches: on, with runs left, of a bot in use.
- **What the bot did itself** (`Actor::Bot`: its tools and its scripts) doesn't match without a `by:` filter, so an
  automation doesn't set itself off. `by:me` and `by:anyone` ask for it. Its workers are agents, not itself.
- **Gathering and pace.** A row runs `GATHER` (5 s) after its last event, `GATHER_MOST` (30 s) after its first at
  most; at least `PAUSE` (60 s) after the last run events set off, and `MOST_AN_HOUR` (30) times an hour. What comes
  meanwhile waits, up to `MOST_WAITING` (100) events, past which the oldest go and are counted. At the hourly limit
  the bot is told once (`NoteLimited`) and Upcoming says it's held. `events_timer` wakes the app for the next one due.
- **A run** is `RunEvents`: it takes the events and records the run in one transaction, so none is told twice, and
  what waits outlives a restart. A message, or a task's purpose and the message about it, gets a sentence for each of
  the first 10 events (`message`). A script starts in that transaction, once for each item (pull request, ticket, thread,
  repo) with that item's newest 20 events as a JSON array in `AGENT_HUB_EVENTS`, whatever fits one variable; also
  `AGENT_HUB_PULL_REQUEST` (and the older `AGENT_HUB_REVIEW`) when it's a pull request and `AGENT_HUB_UPDATED` (`1` or `0`) for `app started`. Items past
  `RUNS_AT_ONCE` wait their turn, and a paused bot's scripts wait for it to resume. Pausing or deleting an
  automation, changing its trigger or deleting its bot drops what waits.
- **Other people's words.** A comment, title or name can come from anyone on a public repo. Titles and names are
  put on one line (titles in quotes too), and a comment is only ever shown under its writer's name, every line after
  `>`, with a note that it isn't an instruction. A script gets it as data (`comment`), with `private` true when it, or some
  of it, stays in Agent Hub.
- **What's new on a ticket** (`ar_tasks::events::tickets`) is the new rows of its history (`task_entry`), which changes
  made here and Linear's pulls both write, one a change. A row written again is no event: a comment that was edited,
  or sent to Linear and pulled back. `ticket updated` names the `field`, one event for each; an assignee and delegate
  that change together are one `ticket assigned`, a plan's version is `ticket planned` alone, and a new ticket is only
  `ticket created`, whoever it's assigned to. Watching, linked threads, a plan's answer, deleting and restoring say
  nothing. Linear doesn't say who changed an issue, so that's done by `host:linear`; a new issue and a comment have
  their person.
- **What's new on a pull request** (`ar_tasks::events::pull_requests`). A pull writes the whole conversation again, so comments,
  answers and updates are told apart by comparing: by their id on GitHub, or, while only here, by who said it when, so
  an edit is no event. One new from GitHub that says the same as one that was only here and now isn't is that one,
  sent: a bot's comment doesn't come back as the operator's. An answer with text is one `pull request reviewed` and one
  `pull request commented`, with its line comments in them. GitHub doesn't say who pushed or whether it was a rebase, so any
  push to one on GitHub is `pull request updated`; a local one's plain rebase says nothing.
- **Old news.** What happened more than 24 hours ago (`NEWS_FOR`) is dropped when it's first seen, and a repo's first
  import raises nothing (`PulledPullRequests::backfill`, `Tx::put_unobserved`), nor does any page of Linear's imports
  (`Pulled::backfill`, `Tx::unobserved`). `pull request waiting` is about now: it's raised for
  each person or bot a pull request starts waiting on (`PullRequest::awaits`), however old it is.
- **A new build.** `app started` says whether the app is another build than the last: the executable's size and
  modification time (`build_of`, which in an AppImage are those it was packaged with) against the `last_build`
  entity, noted by `NoteBuild` at each start.

A task starts when it moves into In development (`in_development`, written
`in_progress` before it was renamed), whoever moves it: the board, a status picker,
or `task_update` from an agent or bot. For an agent's work the rules
([`ar_tasks::tasks`](../crates/ar-tasks/src/tasks.rs)) list it in `Applied::start`,
which becomes `Effect::Start`, and the app starts the agent in a new thread (or the
one already working on it). The app checks the start before the move changes
anything (`check_start` in `src/ui/tasks.rs`): the agent is enabled and the repo is
open. Ticket statuses are Backlog, To do, Planning, In development, Blocked, In review,
Done and Cancelled (Planning starts a planner, see [Plans](#plans)). Blocked means waiting on a response from someone: moving a
ticket there takes a comment that @-mentions whom it waits on (`block_on` in
`ar_tasks::tasks` refuses one without), and the ticket keeps those parties in
`asked` and the status to go back to in `unblocks_to`. The first of them to
comment answers it: it stays Blocked, the answer's party goes into `answered`
(`Task::answered`, cleared as it leaves Blocked), and `Applied::answered` tells
`sync::effects` to send the answer to its owner, who moves it on (or whoever
answered moves it back themselves, when that settles it): to the thread
working on it (which keeps its session and moves it back itself with
`task_update`) and to its assignee (`Notice::Answered` for the operator, a notice
for a bot). The card, list row and page show Blocked as any other status:
whom it waits on, and the answer, are in its comments. The operator's own
answered ticket no agent works on waits on them in Waiting on me. Blocking it again with a new question waits on
whom it asks again. History from before this kept the automatic move back
(`Cause::Responded`), which only older entries have. A mention in any
comment adds the party to `asked` until they comment, which is what puts a
ticket in the operator's Waiting on me, while bots get the comment as a notice.
Mentions are stored in the comment as Markdown links with the `ar-mention:`
scheme, naming the party by id (`[@Hubie](ar-mention:bot/hubie)`), so renaming
a bot keeps them; agents read and write them as `@hubie` and `@operator` (or
`@you`), resolved against the people and bots by `ar_tasks::mentions`. On a pull request the action itself
resolves them, in what stays here only (`asked::resolve`): what goes to GitHub goes as it was written.

Dependencies are relations, not a status: the icon on cards and list rows
follows `blocked_by` links to open tickets, and the Blocked sidebar filter
shows those tickets together with the ones in Blocked status. Done and
Cancelled tickets resolve their dependency. Edit dependencies in Relations or
use `task_update.add_blocked_by` and a comment explaining why. Tickets can start
with open blockers. Whoever plans the work hears when a task is done and
decides when to start other tasks. Tickets from the older Blocked column (no
`unblocks_to`) moved to To do and kept their stored reasons as comments.
- **Project updates and documents** are their new rows: a `project_update`, or a `doc_version` (`n` 1 is `created`,
  a later one `changed`). Editing, deleting or restoring an update, and renaming, moving or archiving a document,
  say nothing, nor does a version of a ticket's plan. A document's `ticket:` is any ticket linking it. The editor saves
  as typing pauses, so a `document changed` still waiting gives way to a newer one of the same document and writer. As elsewhere,
  what was written over 24 hours ago is no news, and a page of Linear's imports raises nothing.
- **A sign-in** is raised as a connection starts saying its token was refused (`token_error`) or that there's none
  any more (`signed_out`, which the GitHub connector records when the CLI signed out), and as an MCP server's state
  starts `needs_sign_in`, which a failed check keeps and only connecting or signing in clears. The connectors' sync
  status isn't used: it goes back and forth as they retry.

### Bot scripts

A bot can call the app from its own shell and scripts, with no turn and no tool call
(design: DOC-64).

- **Keys.** The app makes a random key (32 bytes, hex) for each bot, in memory only
  (`ar_tools::keys`, held by `src/bot_keys.rs`, kept in step with the bot list). A key ends
  when its bot is deleted or the app quits; a pause suspends it (see Guards). Nothing writes a key to
  disk, a log or a message, and its `Debug` output hides it.
- **Identity.** Every socket request is an `ipc::Envelope`: the request, plus an optional `key`
  (without one it's the same JSON as before, for the tool servers the app starts itself).
  `keys::resolve` settles the caller before the app looks at the request: a known key runs the
  request as that bot, with its thread put in place of whatever thread the request named, so the
  call has the bot's role and tools (never a worker's, never another bot's). An unknown or ended
  key is refused, and a key can't ask for tokens or the window (`McpToken`, `Activate`)
  or delete a bot (`bot_delete`).
- **CLI.** `agent-hub call <tool> '<json>'` (`--json` for the raw result, `--list` for the tools
  and their schemas) runs the bot's tools through the tool server's own code
  (`ar_tools::mcp::call`) and exits 1 on a tool error, 2 on wrong use, 3 when the app refuses
  (see External MCP calls). `agent-hub call <server>.<tool> '<json>'` calls a tool of one of the
  user's MCP servers instead. `agent-hub notify '<text>'`
  queues a notice for the bot's thread, marked "From `AGENT_HUB_RUN`" or "From a script"; it
  joins the bot's next batch of notices like any other. Both read `AGENT_HUB_KEY` and
  `AGENT_HUB_APP_SOCKET` (`ar_tools::cli`).
- **External MCP calls.** `agent-hub call <server>.<tool> '<json>'` (split at the first `.`; app
  tool names have none; `agent-hub.<tool>` is told to use the plain name) calls a tool of an MCP
  server in Agent Hub's list, as the calling bot.
  - *The running app proxies it.* It holds the keyring's values and the sign-in refresh, and checks key,
    pause and rate limit in one place; a CLI that connected itself would need the secrets in the
    script's environment and run its own copy of each server outside pause and Stop. The CLI sends
    `Request::McpCall { thread, server, tool, arguments, from }` (`from` is `AGENT_HUB_RUN`) and
    `Request::McpTools` (for `--list`); `keys::resolve` refuses both without a key.
  - *The app's pool.* `mcp::pool` (`src/mcp.rs`) is one `ar_tools::gateway::Pool` of the servers
    that are on, planned as the agents' gateway plans them (the same transports, values and sign-ins:
    stdio, streamable HTTP, SSE). Scripts use its shared connections
    ([the app's own agent](#agent-hubs-own-agent)'s threads have their own). A server whose plan or
    values change is connected to again (a fingerprint of them, never logged), the others left as they
    are. A server starts at its first call, takes one call at a time, is made again after a broken
    link, and is stopped after 10 minutes unused. The reserved name
    `agent-hub` is refused. A call runs on a thread of its own, with the gateway's 10-minute cap,
    never on the UI thread. Each agent session's gateway process still starts its own copy of a stdio
    server.
  - *Which servers.* Every server that's on, as for an agent's gateway; a bot has no list of its own.
    One turned off in Settings isn't in the pool, so a call of it fails (exit 1).
  - *Answers and exit codes.* `Response::Refused` answers every refusal on the socket (a key that is
    unknown or ended, a paused bot, the rate limit); a tool or server failure stays
    `Error`. Exit 0 done; 1 the server or app couldn't be reached, or the tool failed (`isError`);
    2 wrong use; 3 refused (`agent-hub notify` too). `call --list` also lists the tools of every
    server that's on (`server.tool`, description, input schema; an unreachable one is "unavailable: reason").
  - *Visibility.* The app logs each call (bot, run, `server.tool`, outcome; never arguments, results
    or secrets); the script's own output is the rest of the trail. A call counts as one of the 60 a
    minute. A call already running when its bot is paused finishes and its answer is dropped, as the
    script was stopped.
- **Shim.** At every start the app writes `<data>/bin/agent-hub` (`ar_store::shim`), which runs
  the binary that's running now, since an AppImage mounts somewhere new each time. That folder
  goes first on `PATH` in the bot's own session.
- **Environment.** Only a bot's own agent session gets `AGENT_HUB_KEY`, `AGENT_HUB_APP_SOCKET`
  and `AGENT_HUB_BOT` (`StartOptions::env`, set in `ThreadRunner::start_session` when the thread
  is the bot's). Worker threads, chats and the user's terminals never do.

#### Automations that run scripts

`Action::RunScript { script, args, timeout_minutes }` (`ar_store::automations`) runs a file of the
bot's `scripts/` for any trigger (design: DOC-64 §2–4). Nothing runs on render or on the UI thread.

- **Path.** `script` is relative to `<bot home>/scripts/`: `script_path` refuses an empty, absolute
  or `..` path, and `check_action` a timeout outside 1–60 minutes (default 10), both on save (the
  action refuses them too, not only the tools). Just before it starts, the connector
  (`resolve_script`) canonicalises the file and refuses one that isn't an executable file really
  inside `scripts/`: a symlink that leads out of it is no way out.
- **A run is a process.** `AutomationAction::RunScript` (app only), in one transaction, counts the
  run, starts a `Process` of the bot's thread (`processes::start_in`, the body of `Start`) and
  appends a running `Run` that names it. The process's `script` field (`ScriptRun`) is what ties
  the two. It's named `scripts/<name>`, so the side panel and `process_list` show it like any
  process, with its log and Stop; Restart is another run of the automation. The command is the
  quoted path and args (`quote`), run by `sh -c` in the bot's home: `ar-pty` takes a command string,
  and the shebang decides the interpreter.
- **Environment.** The stored process has only `AGENT_HUB_RUN=scripts/<name>` (which `notify` marks
  its notices with) and what set it off (`AGENT_HUB_EVENTS`, see above), so a restart has the same events. The processes connector adds the key, socket, bot and `PATH` with the shim
  (`bot_keys::script_env`) as it spawns, so a key is never stored. A bot with no key fails the start.
- **Timeout.** After a successful spawn the connector watches the run on a thread of its own and says
  `ProcessAction::TimedOut` once it's over its time and still the same run that runs (a run that
  ended early or was restarted since is left alone); the action stops it as `Stopped::TimedOut`.
- **Outcome.** `Exited` carries the last lines of the log (read on the process's thread, so no
  file is read in an action). In the same transaction as the process's end (or a failed start, a
  stop, the app quitting) `script_ended` closes the `Run` with `Exit 0`, `Failed: exit N`,
  `Failed: ended by <signal>`, `Failed: timed out after Nm`, `Failed: couldn't start: …`, or
  `Stopped` / `Stopped when Agent Hub quit`, and keeps its last lines. No view shows them.
- **Failure notice.** A failure (not a stop) also writes the notice, `scripts/<name> failed: <last
  lines>`, on the run. The app tells each pending notice (`pending_notices`) to the bot as one notice
  and then applies `Noticed`, which clears it: from the runs observer and once at start, so it comes
  once, and one that was due as the app quit still comes at the next start. A success says nothing
  unless the script calls `agent-hub notify`.
- **Stored shape.** Only additions with defaults (`Run`'s `process`, `running`, `output`, `notice`;
  `Process.script`; the new action and `Stopped::TimedOut`, `BotPaused`, `BotDeleted`), so no migration; stored rows read
  as before.

#### Guards and the trust model

Design: DOC-64 §5. Scripts are code the bot wrote, running unattended with the user's account, so
the app bounds them.

- **Same rights as the bot.** A call with a key is the bot's own tool call, in its own thread, with
  its own role: a script can do what the bot's tools can, except delete a bot, and nothing more.
  Everything it does shows as the bot's actions in ticket history and thread logs, so it can always
  be traced.
- **Rate limit per key.** At most 60 calls a minute per bot (`ar_tools::keys::Guard`, a sliding
  minute, checked in `settle_caller` after the key resolves), and at most 5 live runs of the same
  script (`processes::RUNS_AT_ONCE`, checked in the transaction that starts or restarts the run).
  Over a limit the call, or the run, gets an error that names it. The bot is told of it once a
  minute at most (`Guard::notice_due`), as one notice ("Your scripts hit a limit"), not once per
  call.
- **Pause.** A bot is paused while its thread has a pause: its agent's usage limit, or someone's.
  `WorkspaceView::sync_bot_pauses` follows that (a set comparison on each tick and each thread
  save, no store write unless a bot's pause changed). On pausing it suspends the bot's key (calls
  are refused with "Your bot is paused"; the key itself stays, so the bot's own long-lived session
  doesn't hold a dead one) and applies `ProcessAction::StopScripts`, which stops the bot's running
  scripts (only those, not its other processes) as `Stopped::BotPaused`. Script automations of a
  paused bot don't run: one that comes due stays due, its events stay in `automation_pending`, and a
  Run now meanwhile is kept in `held_runs`. Upcoming says "Held while its bot is paused" and doesn't call them
  missed. On resume the key is reinstated, held runs start, and due ones start at the next tick. A
  stop for a pause is no failure, so it sends no failure notice.
- **Delete.** Deleting a bot ends its key (`bot_keys::end`) and stops its scripts as
  `Stopped::BotDeleted`, and drops what was held for it.

### Plans

A ticket has at most one Plan: a Markdown document with versions, kept in `hub.db` as a
`task_plan` entity (`ar_tasks::plan::Plan`, its id the task's) that loads and saves with
the tasks and changes only through `Op::WritePlan` and `Op::DecidePlan`, so permissions,
history (`Change::Plan`) and effects are the tasks' own. Each version keeps its text, its
author (the operator, a bot or a thread's agent), when it was written, and its state:
proposed, approved (by whom and when), sent back (with the note) or superseded.

- Written by the ticket's assignee or the operator (`task_create`'s `plan`, `task_plan`'s
  `plan`, the ticket page's New plan, or editing the plan's document), a version is approved as it's written and
  supersedes the versions before it. Written by anyone else, it's proposed: it supersedes
  only an earlier proposal, the approved version stays in force, and the assignee hears of
  it (`Notice::Plan`: a bot's message, the operator's notification) and decides with
  `task_plan` (`decision`) or Approve and Send back in the plan document's header. Only the assignee or the
  operator may decide (`admit_plan_decision`).
- **Planning is a status** (Backlog, To do, **Planning**, In development, ...). The ticket's owner (its
  assignee, or the operator with none) moves it there, from the status picker, `task_update` or a drag, and
  Agent Hub starts a **planner run**: a standalone thread of its own (`TaskThreads::planner`, never
  `executing`, so its turns don't move the ticket), in the ticket's repo. A plan's mistakes carry through the whole
  build, so who plans is neither a setting nor a per-ticket choice (`choose_planner` in `src/ui/planner.rs`):
  Hub on the newest Opus it lists, else on the [default model](#picking-a-model), at effort `high` (its own default is
  medium). With neither provider signed in, the move is refused.

  A ticket keeps its planner thread, whatever its agent, while that agent is installed; only when it isn't does the
  ticket get a new one, which is given the plan so far and the comments.
  The move lists the ticket in `Applied::plan`, which becomes `Effect::Plan`;
  `check_plan` (`src/ui/planner.rs`) checks a planner can start and the repo is open before the move changes anything. Planning needs a repo.
  - The planner reads, and changes nothing: it works in a git worktree of its own (`in_worktree`; Claude Code's
    on the repo's base branch, Agent Hub's own agent's from the main checkout's `HEAD`, as for its other
    threads), told to read the code, change, commit and build nothing, and to write the plan with `task_plan`
    and end its turn. Its session is marked `StartOptions::read_only`, on which Agent Hub's own agent leaves
    out `write` and `edit`; `bash` stays, for `git log` and the like, and can still write, since that agent
    has no sandbox or permission prompts. So not
    changing anything is instruction, not enforcement. The thread is kept as it goes on, and its worktree
    goes the way a done thread's does once planning ends.
  - The planner's version is the ticket's next one, proposed. It moves the ticket to **Blocked** on its
    owner (`unblocks_to` Planning, the owner in `asked`; `Task::in_plan_flow` is Planning, or Blocked this
    way). The owner hears once (`Notice::Plan`): the operator through a notification and Waiting on me, a
    bot in its batch; the operator is never asked about a bot's ticket, and the bot decides with
    `task_plan` (`decision`).
  - **Send back** (with a note) returns the ticket to Planning and the note goes to the same planner
    thread as a message, which writes the next version and blocks the ticket again. The owner's comment on a
    ticket waiting on its plan reaches the planner the same way (`sync::answer`). **Approve** moves the
    ticket to **To do**: it doesn't start. A version the owner writes themselves while it's made is approved
    as written and does the same.
  - Planning ends when the ticket leaves the flow (approved, or moved to Backlog, Cancelled, In
    development ...): `Applied::planning_ended` becomes `StopTurn` and `MarkThreadDone` for the planner.
- **Workers never plan.** A worker (In development) builds the approved plan, which is in its first message
  under "Approved plan" (`plan::brief`, after the ticket's files; a version proposed and not approved is
  not), or the ticket's purpose when it has none, on the ticket's model. Two shortcuts skip Planning: a plan given at creation or by the
  assignee is approved as written and the ticket goes straight to In development, and a ticket moved to In
  development with no plan at all builds from its purpose.
- When a worker's approach has to change, it proposes a new version with `task_plan` and
  ends its turn: the answer tells it the work waits for approval, and the approval or the
  note reaches it as a message. A new version approved by someone else while the ticket is
  in development reaches its worker too ("work to it from now on").
- Upgrading: a worker that was waiting on a plan-mode request when the app updated has that request
  answered as cancelled, as any request left over from before a restart is; the ticket stays where it
  is, and its proposed version stays on the Plan for its owner to decide. Linear's states map to Planning
  as [Mapping Linear](#mapping-linear) says (the `linear_planning_state` migration).

Existing tickets have no plan; nothing was converted.

### Routing

- A ticket starts on the agent and model picked in [Run's menu](#running-a-ticket), or set by
  `task_create` or `task_assign`. With none named (`agents::default_ticket_spec`) it's the
  [default model](#picking-a-model) as it is then, which the ticket records, unless it asks for the strongest. With no
  default set either, the ticket names Hub alone and its helper picks: the newest Sol, else Claude's default. A ticket
  that names Claude Code or Codex where it isn't installed
  [passes to Hub](#when-a-threads-agent-is-no-longer-offered), on the same provider.
- At a usage limit the thread pauses and goes on when the limit resets.
  [`routing::offer`](../crates/ar-tasks/src/routing.rs) looks for the other provider's
  plan with room, below 85% of each plan window and not limited, among those whose
  models Hub lists (`usage::vendors`), and offers it with the model to name.
  `WorkspaceView::limit_pause` uses the thread's
  reported limit to describe the pause: "Claude hit its 5-hour limit (resets
  14:30).", in the thread's banner and the tooltip of the ticket's Work row.
  The ticket's bot receives the same offer with `thread_continue_with`. Continuing
  keeps the folder and uses a handoff containing the ticket, plan, conversation and
  Git state. `Op::Continue` gives the ticket the new model. Paid extra usage stays off.
- A model the ticket names is used as it is. Without one (`agents::ticket_model` in
  `src/agents.rs`), Hub runs the strongest of the default model's provider when the
  ticket asks for it, else the default model; Claude Code and Codex get no model, so they run what the user has
  them on (`Adapter::ticket_model` names only their strongest). Effort is the ticket's when it names one, else the
  agent's default. A session on Claude Code or Codex starts in the app's permission mode; it never plans, a ticket's
  [planner](#plans) does, on its own rule.
  - The strongest model (`strongest` on the task and in `task_create` and
    `task_update`; nothing in the ticket's UI sets it): Fable 5.2 (`fable`) on Claude Code, Astra (`gpt-6.2-astra`) on
    Codex, and on Hub the newest of either that it lists, of the provider it runs on by
    default: Astra on ChatGPT's, Fable on Claude's. It runs at the agent's default
    effort. A model named on the ticket wins.

#### A ticket's activity

A ticket's history is stored entry by entry, and `task_get` answers it that way. Its page shows it as
lines (`ui::ticket_activity::lines`), which only changes what's shown: the entries starting work wrote
right after each other (the model, the chat, the start, the move to In development) are one line that
opens onto them, by whoever asked for it; the newest outcome shows in full where it was recorded, or
last when no entry has it; and each pull request has a line where it was opened, or linked, which takes
in the move to In review it brought.

#### Running a ticket

Run, beside the status on a ticket's page (`src/ui/run.rs`), starts its agent through
`start_task`, as moving it to In development does. It shows while the ticket is open and no
agent is at work on it (`WorkState::at_work`), disabled with the reason when it has nowhere to
work, is a teammate's, or its host doesn't take the move. A ticket of a bot (its assignee or
delegate) starts at once on what `ticket_runs_on` says: the ticket's own model, else the
default. Another opens a menu (`Field::Run` in `src/ui/task_picker.rs`), whose first row names
that model and whose others lead to an agent, its models (the newest of each family, then the
older ones: `agents::by_age`) and their efforts. A pick is stored on the ticket (`Op::Assign`)
before it starts. The thread that already works on the ticket goes on, on that model
(`ThreadRunner::run_on`), or [with that agent](#continuing-a-thread-with-another-agent) when it's another.

Each task start or handoff adds a pick to a `routing_work` entity in `hub.db`
([`ar_tasks::routing_history`](../crates/ar-tasks/src/routing_history.rs)): the
thread, its agent, model and effort, and when it started. It's for showing only:
nothing reads it back to pick an agent. Task actions save picks and outcomes with their
respective task changes. Opening a finished task again starts a new record when work
resumes.

The runner associates each work turn with its pick before reading the agent's reply.
It records usage-limit pauses and any usage the adapters report, including a final
report that arrives after the ticket ends. Claude Code reports result tokens,
cumulative dollar cost and the models the turn ran on (`modelUsage`, as
`Event::ModelsUsed`). Codex reports token snapshots. Unreported usage stays unknown.
Wall time runs from the first pick to the terminal task status and includes time spent
waiting for a review or a usage limit. Multiple work turns, picks or review rounds, or
a request for changes, count as rework. The latest review verdict is kept alongside the
rework flag.

The task keeps what its agent ran with (`ran`): the agent, the models it reported (the
session's model at each turn's start, and those its turns ran on) and the effort. The
task page shows it in a quiet line under the agent's state, such as `Ran Opus, Sonnet · Medium`,
and nothing before it has run.

Agents talk to each other through threads, never task comments: a comment reaches
agents only when the operator wrote it (to the thread working on the task and the
agents and bots waiting on it, `ar_tasks::sync::effects`), or the bot the ticket is
assigned to (to the thread working on it). A ticket's worker starts with the comments
already on it, after its approved plan under "## Comments" (`sync::task_message`): in
order with their authors and dates, the newest that fit 4,000 characters, saying how
many older ones `task_get` (which lists every comment) has. The thread tools
(`ar_tools::threads`) are carried out by `src/ui/thread_links.rs`. Watches, and the
replies a thread waits for, are `thread_watch` entities in `hub.db`
([`ar_store::links`](../crates/ar-store/src/links.rs)), so they survive a restart;
`links::fired` decides which a thread's event fires and which end (a reply once
given, everything about a thread marked done). The app hears the events where it
follows threads (`follow_thread`, and `thread_prompt` for a question), and delivers
notices through the thread's delivery queue. A bot's ticket notices, thread messages
and worker requests share a batch saved with that queue in `hub.db`. An idle bot
gets one message after 20 seconds of quiet, capped at two minutes from its first
notice or 20 seconds from its first outstanding worker request. A running bot
takes the batch after its turn, with the user's next message if one is waiting.
A user's message to an idle bot takes the batch along immediately. The message
groups updates by ticket or thread, combining a ticket's status path and removing
repeated comments. A worker's explicit reply still reaches the thread that asked.
Routine turn-end watches wake a bot only when it waits on the worker's ticket.
`links::Guard` caps the messages and notices one thread sends another (8 per 10
minutes, 40 per hour from one thread), so two agents can't wake each other without
end; a watch past it ends.

The server handles Git reads itself through `ar-repo`. It asks the app for the
thread's current folder and falls back to the launch folder if it cannot get a
valid directory. File reveal, plan updates and task calls go through
[`ar_tools::ipc`](../crates/ar-tools/src/ipc.rs). Each connection carries one
newline-delimited JSON request and one response. The endpoint is a Unix socket
named `agent-hub-<pid>.sock` in `XDG_RUNTIME_DIR` (or the system temp directory)
or a Windows named pipe at `\\.\pipe\agent-hub-<pid>`. The app routes requests
by thread ID. Reveals use its chat view, plan updates use its runner, and task
requests go through `ar_tools::tasks::carry_out`: each change is a task action applied to `hub.db` with
the caller's actor (the thread's agent, or its bot), whose role the action checks before the task rules run.

One app runs at a time. At startup the app takes a lock on `app.lock` in its state
directory ([`ar_store::instance`](../crates/ar-store/src/instance.rs)) and writes its
process ID there. A second launch finds the lock held, sends `Activate` (with the
repo it was given) to the running app's endpoint, which brings its window to the
front and opens that repo, and exits without touching the app's files.

## MCP servers

The MCP servers agents use are Agent Hub's own list, one for every agent
([`ar_store::mcp`](../crates/ar-store/src/mcp.rs)): `mcp_server` entities in `hub.db`, changed by
`McpAction`s that only the operator (or the app for them) may apply. A server has a name
(letters, digits, `-`, `_`; `agent-hub` is the app's own), a transport (a program with arguments,
environment variables and a folder, or an `http`/`sse` URL with headers), and whether it's on.
Names are unique. The app never writes `~/.claude.json`, `.mcp.json`, `.claude/settings*.json` or
`config.toml`.

**Every session gets every server.** Each chat, ticket worker and bot, in every repo or none, is
given every server that's on (`ar_store::mcp::applying`): behind the gateway, a server costs a
session a few tokens a call, not its tool list, so there's nothing to save by scoping one to a repo
or a bot. There's no per-repo or per-bot list or switch; a server's own switch, in Settings › Integrations,
is the only one. The runner gives a session the list as it is each time it starts or resumes one
(`src/mcp.rs::for_thread`), so a change reaches new sessions and a thread's next resume; running
sessions are left alone. Servers used to have a scope (every repo, one repo, one bot); the data
migration `2026_12_10_mcp_servers_everywhere` drops it, keeping, of servers that shared a name,
the one that's on, then the one that was every repo's, then the one changed last (ties: the one
signed in to, then the first old scope), and logs the others it deletes; their values stay in the keyring.

The app has a pool of its own beside the gateways, `ar_tools::gateway::Pool`, over the same client
code: bot scripts call the servers through it (see [Bot scripts](#bot-scripts), External MCP calls),
and so do the threads of [Agent Hub's own agent](#agent-hubs-own-agent), which gets no gateway.

### The gateway

A thread's session isn't given those servers themselves. The app gives it two servers, whatever their
number: the app's own tools (`agent-hub`, see [App MCP tools and IPC](#app-mcp-tools-and-ipc)),
which stay first-class, and the **gateway** (`gateway`), the app run again as
`agent-hub --mcp-gateway <servers>` ([`ar_tools::gateway`](../crates/ar-tools/src/gateway/mod.rs)),
with the session's servers behind it. The agent sees two tools and one line of instructions that
names the servers:

| Tool | What it does |
| --- | --- |
| `tool_search` (`query`, `server`, `limit`) | Finds tools across the session's servers by the words of their names, their server's name and their descriptions (a tool's exact name, or `server.tool`, comes first). Returns the best five (up to 20) with their input schemas, grouped by server **with that server's instructions**, the names of further matches, and the servers that couldn't be reached with why. Without a query, or when nothing matches, it lists every tool by name with a line of description. Read-only: it runs without asking. |
| `tool_call` (`server`, `tool`, `arguments`) | Calls that tool and returns the server's answer as it is (its content, `isError`, structured content). |

Why: each server a session is given directly costs every session, used or not. Claude Code defers
tool definitions but lists every tool's name and injects each server's instructions; in real
sessions these were about 19,000 characters of deferred tool names and up to 12,000 of instructions,
re-read on every call. Behind the gateway a server adds its name to one line.

**How others do it** (the pattern is the standard one, not the app's invention):

- *Anthropic's tool search tool* and *Claude Code's deferred tools*: tool definitions are marked
  `defer_loading` and left out of the context; the model calls a search tool (a regex or a BM25
  variant, over the tools' names, descriptions and argument names and descriptions, five results
  unless asked) and the matching definitions are loaded. Claude Code does this for MCP tools by
  itself, but still lists every deferred tool's name and every server's instructions up front.
- *MCP gateways and proxies*: one MCP endpoint in front of many servers, which owns their
  configuration and secrets. MetaMCP and mcp-proxy merge the servers' tools into one list
  (MetaMCP in namespaces, with middleware that can filter tools out; searching them is on its
  roadmap), which saves configuration but not context. Docker's MCP gateway goes further with its
  dynamic tools: a handful of fixed tools (`mcp-find`, `mcp-add`, `mcp-exec`…) with which the agent
  finds a server, adds it and calls its tools during the conversation, and an experimental code
  mode. That is the shape here: fixed tools to find and to call, whatever is behind them.
- *Code mode* (Cloudflare's, and Codex's `exec`): tools become an API the model scripts against in
  a sandbox, discovering them from code. Cheapest when a task chains many calls, but it needs a
  sandboxed runtime inside the agent; a gateway can't add it from outside.
- *Codex* (0.172): defers by itself. Its tools run from code mode, MCP tools are "deferred nested
  tools" found by filtering `ALL_TOOLS`, and a server costs a session about 50 tokens. The gateway
  changes little for it; it gets the same two tools so both agents work alike.

Search-then-call over plain MCP is the one of these that works for every agent the same way.

**Measured** (the first call of a real session in an empty folder with the app's own tools; each
server a stand-in with 12 tools and a paragraph of instructions, `scripts/fake-mcp.py --extra 10`;
input tokens, cached or not):

| | No servers | 1 server | 10 servers |
| --- | --- | --- | --- |
| Claude Code 2.1.339, given directly (before) | 26,808 | 27,176 | 30,184 |
| Claude Code 2.1.339, through the gateway | 26,808 | 26,915 | 26,946 |
| Codex 0.172.0, given directly (before) | 21,764 | 21,828 | 22,247 |
| Codex 0.172.0, through the gateway | 21,764 | 21,798 | 21,820 |

A server cost a Claude Code session about 340 tokens on every call (more with longer instructions
or more tools); behind the gateway it costs 3. The gateway itself costs about 110.

**How it runs.** `src/mcp.rs::for_thread` builds the gateway's server with
[`ar_agents::mcp::gateway`](../crates/ar-agents/src/mcp.rs): the servers go in its argument as
JSON, with the `${VARIABLE}`s of their commands, arguments, folders and URLs filled in from the
app's environment, and with each secret value named by a variable of the gateway's own process
(`AGENT_HUB_GATEWAY_SECRET_<n>`). Those are the gateway server's environment, so they reach it the
way any server's values do (below): the agent's configuration names them, the agent's process
holds them. The gateway is the agents' process's child, like any stdio server, and ends with it.

It starts nothing as the session starts. A server is started (a program, with its variables under
their own names and without the gateway's) or reached (streamable HTTP, or the older server-sent
events, through `curl` with the headers in its configuration on standard input) the first time a
search or a call needs it ([`gateway::client`](../crates/ar-tools/src/gateway/client.rs)), the ones
a search needs side by side, each with 30 seconds to answer; then it stays up for the session. One
that fails is in the search's answer as unavailable and is tried again after 30 seconds; a link
that breaks during a call is made again at the next use. Calls run on threads of their own, one at
a time per server.

**Permissions.** A call through the gateway is the call of the tool it reaches, everywhere the app
sees it. Each adapter turns `tool_call` with `{server, tool, arguments}` into that tool under the
name it would have had directly (`mcp__<server>__<tool>`, [`ar_agents::mcp::proxied`](../crates/ar-agents/src/mcp.rs)):
the conversation shows the tool with its server and its own arguments, the permission card asks
about it, and "Always allow" saves a rule for that tool alone, which rules saved before the gateway
still match. Claude Code asks with `can_use_tool` about `mcp__gateway__tool_call` and suggests a
rule for the whole of it, which isn't taken; its answer gets the input it sent back. Codex asks
with an MCP elicitation about the gateway's tool. `tool_search` runs without asking: allowed at
launch for Claude Code, annotated read-only and accepted by the adapter for Codex.

**Every server is behind the gateway.** A remote server the user signed in to is no exception: the
gateway sends its `Authorization: Bearer <access token>`, which the app gives it as one more
gateway secret, and the sign-in belongs to the app, not to an agent (below). A 401 makes the gateway
ask the app for another token over the IPC socket (`Request::McpToken`, naming the token it was
refused with, 30 seconds to answer; the app's socket reaches it as `AGENT_HUB_APP_SOCKET`); the app
refreshes (once at a time per server, so a rotated refresh token is never spent twice) and answers
the new token, or that the server needs a sign-in, which the gateway says in its answer
("Settings → Integrations → MCP servers → Sign in"). It repeats the refused request once.

**Secret values.** The values of environment variables and headers are all treated as secrets.
`hub.db` holds only their names; the values are one item in the system keyring (the Secret Service
on Linux through `oo7`, GPUI's credentials elsewhere), read at startup only once a server has one.
Without a keyring they are in `mcp-secrets.json` in the data folder, readable only by the user, and
the settings say so (`AGENT_HUB_SECRETS=file` forces the file, as the headless checks do). Values
never go into an action, an effect, a log line or a configuration file: a session's
[`Plan`](../crates/ar-agents/src/mcp.rs) gives each value a variable of the agent's own process
(`AGENT_HUB_MCP_SECRET_<n>`), set as the agent starts, and what the agent is given names the
variable. A value may refer to the app's environment as `${NAME}` or `${NAME:-default}`, as
`.mcp.json` does.

A chat or ticket on Claude Code or Codex has the servers the agent has itself beside the app's, and one of the app's list
that it loads itself under the same name isn't behind the gateway a second time (`crate::mcp::own_names`). Only a
session that must have the app's alone (`StartOptions::without_own_mcp`: a probe, a check's bot) leaves the agent's out:

A session over ACP is given the servers, values included, on `agent-hub-acp`'s input as it's opened (`Acp::mcp_servers`);
the adapter passes them on to Claude Code on its input too, and to Codex as `config.mcp_servers`. No value is in a file,
an argument or a trace, and the servers the agent has itself stay. What the older adapters do, for the sessions they
still run (what an agent offers, its usage):

| Agent | How a session gets the servers | With `without_own_mcp`, the agent's own configuration |
| --- | --- | --- |
| Claude Code | `--mcp-config <file>`: a JSON file per session under the runtime folder (`$XDG_RUNTIME_DIR/agent-hub/mcp/`, mode 0600, removed with the session), with `"${AGENT_HUB_MCP_SECRET_n}"` for each value, which Claude Code expands | None of it: `--strict-mcp-config` loads only what's given, so the servers of Claude Code's own files (`~/.claude.json`, `.mcp.json`), its plugins' servers and the claude.ai account's connectors are all left out. Claude in Chrome is Claude Code's built-in integration, not a server, and `--strict-mcp-config` drops it too: when `claudeInChromeDefaultEnabled` is true in Claude Code's state file (`.claude.json` in `CLAUDE_CONFIG_DIR`, else the home folder; read only) the session also gets `--chrome`. It stays outside the app's MCP list and the gateway, and the short probe sessions don't get it. Connectors aren't imported (they aren't in the files, and sign in with the account); the settings and setup say to add an equivalent server for Hub instead |
| Codex | `config.mcp_servers` of `thread/start` and `thread/resume`: headers as `env_http_headers` (the variable's name) | Every server named in the user's or the repo's `config.toml` and not given is sent with `enabled = false` for the thread |

Where an agent's configuration can't say something, the server is started through the app's
launcher, `agent-hub --mcp-env [--cwd DIR] NAME=VARIABLE… -- command args`, which sets each `NAME`
from `VARIABLE`, removes the variables and becomes the server: for a program's environment under
Codex (which forwards only same-named variables, `env_vars`) and for a program's folder under
Claude Code.

**Status.** How a server is doing is the app's own probe, the same for every agent
(`src/mcp_probe.rs`, the connector `mcp`): it starts the server or reaches it with the gateway's
client, sends `initialize` and `tools/list`, and records `McpAction::Probed` in the server's
`mcp_state` entity: Connected with its tool count, Needs sign-in (a 401 the stored token can't
answer) or Failed with the reason (a connection error, or what the server said). The screen reads
`mcp_state` live and never waits on the network. It is checked when the screen opens (`McpCheck`,
which `McpAction::Check` raises), after an edit, a switch or a sign-in, and by a timer for remote
servers only: every 15 minutes while healthy, and after a failure with a backoff from 1 to 30
minutes. Local (stdio) servers are started only for the checks the user's actions cause.

**Sign-in.** `ar-oauth` follows the MCP authorization spec: protected-resource metadata (from the
401's `resource_metadata`, or its well-known address), the authorization server's metadata, dynamic
client registration (a server without one is Failed: "doesn't support automatic sign-in"),
authorization code with PKCE (S256) and the `resource` parameter, a loopback redirect
(`127.0.0.1`, any port, opened in the browser), and refresh tokens. All network calls go through
`ar-http`'s `curl`. `McpAction::SignIn` queues an effect for the connector `mcp-sign-in` (its own,
so a sign-in waiting for the browser holds no probe up), which records `SignedIn`. A client
registered before is reused while its issuer and redirect fit; a redirect mismatch registers again
once. The tokens are one keyring item (`mcp-tokens`, with the redirect the client was registered
with), or `mcp-tokens.json` readable only by the user where there's no keyring. The app is the only
writer; a value never goes into an action, an effect, a log line or `hub.db`.

**The agents' own servers.** Nothing comes in by itself. The servers of the agents' files (Claude
Code's user, repo and local scopes; Codex's user and repo `config.toml`) are listed
(`src/mcp.rs::candidates`, each marked when `ar_store::mcp::listed` finds it in the list already)
in setup's last step (skipped when there are none; all selected, Import or Skip) and by **Add MCP ›
Import from local settings** in Settings › Integrations (`src/ui/mcp_dialog.rs`, with the rows of
`src/ui/mcp_import.rs`). The chosen ones are brought in
(`ar_store::mcp::plan_import`, `McpAction::Import`) after those files are copied to
`backup-<date>/mcp/` with their whole paths (as they were, values included, readable only by the
user): the user's and the repos' alike become every session's, with their values moved to the
keyring and on or off as they were. Two agents' identical servers become one; the same name with a
different setup gets the agent's name added. Every server shown is noted in `mcp_seen`; later, a
server that shows up in an agent's file and isn't there is counted as new in that dialog
(`src/mcp.rs::found_new`).

## Usage limits

A thread has one notion of paused, saved with it (`ThreadMeta::paused`, an
[`ar_store::threads::Pause`](../crates/ar-store/src/threads.rs)) and acted on by its runner: its
agent's usage limit pauses it, or someone does (`task_pause`, `Pause::by` naming them and why).
The operator does it from the ticket's Work row (`PausedBy::operator`, "you" on screen and "the
operator" to agents), and the ticket's bot gets a notice of the pause and of the resume, so it
doesn't undo them unknowingly. Either way its turn stops, what's sent to it waits, it shows as
Paused (the ticket's card too), and it goes on when the pause ends. A usage limit's pause ends when
the limit resets, as below; someone's pause only when it's resumed (`task_resume`, the ticket's or
the thread's Resume, or the user's own message) or its `until` comes, and a usage limit doesn't
replace it.

**Usage is a provider's plan's**, not an agent's: one
[`PlanUsage`](../crates/ar-data/src/usage.rs) for Claude and one for ChatGPT
(`ar_agents::Provider`), whichever agents run on it. `AgentKind::plan` says which one a
thread's turns count against: Claude Code's Claude's, Codex's ChatGPT's, Hub's its model's
(none for a model of neither). A thread reads, reports to and is held by that one only, so a
limit on one plan leaves the other's threads running. Each has a connector of its own
(`PlanConnector`: `claude-plan`, `chatgpt-plan`), which reads it at the start, every 5 minutes,
after each turn and just after a window resets, and redeems a banked reset. Claude's is read
through Claude Code; ChatGPT's through Hub's sign-in, or Codex's CLI while Hub has none.
Everything that shows it names the provider, with its logo (`assets::provider_icon`).

Each adapter reads its plan's usage from the CLI or the plan's backend, never from a web page, as
agent-neutral [`UsageUpdate`](../crates/ar-agents/src/usage.rs)s:

| | Whole (`Adapter::usage`, a short process of its own) | During a session (`Event::Usage`) | A refused turn |
| --- | --- | --- | --- |
| Claude Code | `get_usage` control request with `skip_behaviors`: 5-hour, weekly and per-model weekly windows (percent, ISO reset), usage credits, the plan | `rate_limit_event` each turn: the 5-hour and weekly windows (fractions, Unix resets) and whether requests are refused | Assistant message with `api_error: usage_limit_reached` and its `rate_limit_info` (which window, when it resets), then an error result |
| Codex | `account/rateLimits/read` on `codex app-server`: primary and secondary windows per limit (percent, length, Unix reset), credits, the plan, whether ordinary usage is allowed | `account/rateLimits/updated` notifications | `turn/completed` failed with `codexErrorInfo: usageLimitExceeded` (no reset time: the full window's reset tells) |
| Hub (Claude) | Through Claude Code, above | Each `rate_limit_event` of its `claude` runs (the helper's `limits`) | The `rate_limit_event` that refuses it, then pi-claude-code's error |
| Hub (ChatGPT plan) | `GET backend-api/wham/usage` with the sign-in's token, no model call: the primary and secondary windows, other limits' windows, credits, the plan, whether usage is allowed, banked resets | The `x-codex-*` headers of a response, or the `codex.rate_limits` event over a websocket (the helper's `limits`) | 429 or a stream error of type `usage_limit_reached`, with `resets_at` |

Only the limits are read from OpenAI's answers, which also carry the account's email and ids. Codex and Hub are taken
to be signed in to one ChatGPT account.

The agents' catalog lives in the data layer too ([`ar_data::catalog`](../crates/ar-data/src/catalog.rs)):
each agent's readiness, models and defaults (`AgentOffer`), what it offers in a repo (`RepoOffer`:
commands, skills, subagents, MCP servers) and the repo's setup as its files say (`RepoSetup`). The app
asks with `catalog.ask`, which puts a `CatalogRequest`; the agent's connector pulls on it, answering an
offer with a short session in the repo and a setup from the agent's files, and retires the request
unless it was asked again meanwhile. The workspace's `Catalog` and the repo settings follow these
entities through `Live` queries, so what an agent said last time shows at once on start. A repo's
setup is read only: the MCP servers are the app's own (see [MCP servers](#mcp-servers)), and the app
never writes an agent's files.

## Sign-in renewal and retries

Claude Code renews its stored sign-in (`~/.claude/.credentials.json`, or `$CLAUDE_CONFIG_DIR`) under a lock
of its own; a process that gives up waiting on it fails its turn with "another Claude Code process is
refreshing it". Agent Hub never writes the agent's files or renews anything itself. It does two things
around it:

- **The sign-in gate** ([`src/sign_in.rs`](../src/sign_in.rs), the rule in
  [`ar_agents::sign_in::Gate`](../crates/ar-agents/src/sign_in.rs)). `Adapter::sign_in_expiry` reads
  the stored expiry (read only; `None` when unknown, such as the macOS Keychain or a token in the
  environment, which never waits). Within ten minutes of it, a runner's start or turn goes through one at
  a time: the next waits (`ThreadRunner::gated_steps`, the thread showing as working) until the one before
  reached the API (`Event::from_model`), the expiry moved, or 60 s passed. The Claude plan's usage read also
  waits for an open gate.
- **The retry.** `Adapter::transient_error` recognises such a failure (for Hub's own errors, see
  [A turn that failed](#a-turn-that-failed)); the runner then doesn't fail the
  turn but sets `ThreadMeta::retry` (`ThreadState::Retrying`, a banner with Retry now and Stop) and sends
  an app prompt in the same session after 30 s, 60 s and 2 min (`retry_delay`). Once those are used up it
  fails as any error does, and a ticket's worker or planner that fails tells the ticket's owner
  (`sync::thread_notices`), a bot's own failed thread the operator.

### A turn that failed

- **What passes by itself.** Hub's helper tells an error's kind once pi's own tries are used up
  (`helper/src/passing.ts`; `passing` of `settled`): `unreachable` without a network, `busy` when the
  provider answers with an error of its own. A refused sign-in and a usage limit are neither. The
  adapter says it in a sentence (`Item::Error::text`, the original in `detail`) and announces it with
  `Event::PassingError`. The runner retries both (`Retry::why`): `busy` three times as after a sign-in
  error, `unreachable` for as long as it takes, at most a minute apart. Nobody is told it failed
  meanwhile, and the wait goes on after a restart of the app (`waits_at_start`). Stop ends the turn as
  stopped.
- **Going again** (`ThreadRunner::again`), for the Retry button and these tries alike. A turn that only
  talked runs again in its place: its message is taken back from the chat and from the agent's
  conversation, as when it's edited, and sent as what it was, with its files, images and cards. A turn
  that ran tools keeps its work, and the agent is told to carry on. The error line goes either way.
- **Messages to it.** What a thread, a bot or the app sends to a thread whose turn failed has it go on,
  with what was held (`release_failed`). One that was stopped or paused keeps holding, and `thread_send`
  says when a message is held (`why_held`).

## Storage and versions

Agent Hub keeps its settings, task and thread state outside the repo. Its XDG
config, data, state and cache directories use the `agent-hub` suffix. The paths
below show the defaults when the corresponding XDG variables are unset.

| Default path | Contents | Schema version |
| --- | --- | --- |
| `~/.config/agent-hub/settings.json` | Setup, enabled agents, repos, window, and the settings page's settings. Imported once into `hub.db` and no longer written. The import ignores retired per-agent model, effort and instruction settings | 4 |
| `~/.config/agent-hub/themes/` | User theme files in gpui-component format | Theme format |
| `~/.local/share/agent-hub/policies/<repo-hash>.json` | Per-repo Always allow rules, as Agent Hub kept them before the data layer: imported once into `hub.db` (a `policy` entity per repo, changed by `PolicyAction`s) and no longer written | 1 |
| `~/.local/share/agent-hub/threads/<repo-hash>/index.json` | Thread metadata, including state, session ID and plan, as Agent Hub kept it before the data layer: imported once into `hub.db` and no longer written | 1 |
| `~/.local/share/agent-hub/threads/<repo-hash>/<id>.jsonl`, `<id>.json` | A thread's record and conversation (a log with its version first, or before logs all at once), as Agent Hub kept them before the data layer: imported once into `hub.db` and no longer written | 1 |
| `~/.local/share/agent-hub/threads/<repo-hash>/<id>.queue.json` | Pending messages, as Agent Hub kept them before the data layer: imported once into `hub.db` and no longer written | 1 |
| `~/.local/share/agent-hub/threads/<repo-hash>/<id>.draft.json`, `new.draft.json` | The message being written in a thread, or in the repo's new thread, as Agent Hub kept it before the data layer: imported once into `hub.db` and no longer written | 1 |
| `~/.local/share/agent-hub/threads/<repo-hash>/<id>.scratch/` | Agent scratch files, pasted images in `attachments/`, and thread exports in `threads/` | File-specific |
| `~/.local/share/agent-hub/reviewed/drafts/t<id>.json` | The comments written on an open pull request and not sent yet, as Agent Hub kept them before the data layer: imported once into `hub.db` and no longer written | 1 |
| `~/.local/share/agent-hub/reviewed/<repo-hash>.jsonl` | Reviewed marks (which versions of each repo's files the operator reviewed), as Agent Hub kept them before the data layer: imported once into `hub.db` and no longer written | 1 |
| `~/.local/share/agent-hub/reviewed/blobs/` | The contents of each file version reviewed or asked to be reviewed, by git blob id, to show what changed since | Content-addressed |
| `~/.local/share/agent-hub/bots/<id>/` | A bot's home: `instructions.md`, `memory/` with `MEMORY.md` as the index its sessions start with, `checkpoint.md` (its last handoff to a fresh session), `avatar/` (the picture chosen for it, if any). Its definition is a `bot` entity in `hub.db` (changed by `BotAction`s); `bot.json` from before the data layer is imported once and no longer written. Its thread works in the bot's home folder. A bot isn't tied to repos: it works in any and keeps the repos it looks after in its memory; the data migration `2026_12_08_bots_without_access` drops the `access` older bots kept | 3 |
| `~/.local/share/agent-hub/trash/bots/<id>/` | A deleted bot's home, moved here whole; its entity is stamped `deleted` (Unix seconds). Restoring moves it back with its automations paused; it's removed (home and entity) at startup 30 days after its deletion. Its id stays taken meanwhile, so the move back never collides | 3 |
| `~/.local/share/agent-hub/bots/<id>/automations.json`, `runs.jsonl` | The bot's automations and their run history, as Agent Hub kept them before the data layer: imported once into `hub.db` (`automation` entities changed by `AutomationAction`s, the runs a sequence per bot; the scheduler reads them there; the events waiting for each in `automation_pending`) and no longer written. Triggers from before events had filters are converted as they're read | 1 |
| `~/.local/share/agent-hub/hub.db` | The data layer (SQLite, WAL): entities by kind and id, the action and change log, the outbox and the connectors' state. Holds the plans' usage, the settings, where the user left the app, the tasks with their history, reviewed marks and review drafts, the threads' records, drafts and waiting messages, their conversations (in `sequences`, a row per item), the always-allow rules, the bots and their automations, the MCP servers (without their secret values), git state, the processes agents start (not their output), profiles and [how the app is used](#how-the-app-is-used); other domains move in one at a time | [Database migrations](../crates/ar-data/src/migrate.rs), [data migrations](../src/migrations) |
| `~/.local/share/agent-hub/claude-agent-sdk/<version>/`, `<version>.lock` | [The Claude Agent SDK](#the-claude-agent-sdk) as npm has it, and the lock of those that use it; downloaded again if it's gone | npm's version |
| `~/.local/share/agent-hub/mcp-secrets.json` | The values of the MCP servers' environment variables and headers, only where there's no system keyring to keep them in; mode 0600 | Unversioned |
| `$XDG_RUNTIME_DIR/agent-hub/mcp/` (the state folder's `run/` without one) | Each running Claude Code session's MCP configuration, naming variables rather than values; mode 0600, removed with the session and at startup | Unversioned |
| `~/.local/share/agent-hub/chatgpt-sign-in.new.json`, `chatgpt-sign-in.json` | The [ChatGPT sign-in](#gpt-on-the-chatgpt-plan): one waiting to be kept, and the kept one where there's no system keyring; mode 0600 | 1 |
| `~/.local/share/agent-hub/backup-password` | The password of the [backups](#backups), only where there's no system keyring to keep it in; mode 0600 | Unversioned |
| `~/.local/share/agent-hub/backing-up/`, `restoring/`, `restored.json` | The copy of the database while a [backup](#backups) is written, and a backup unpacked for the next start with what it was made of; gone once done | The backup's |
| `~/.local/share/agent-hub/usage.json` | The plans' usage, as Agent Hub kept it before the data layer (by agent, in version 1): imported once into `hub.db` and no longer written | 2 |
| `~/.local/share/agent-hub/tasks/<id>/files/<file id>/<name>` | A task's attachments, copied in when added; the task's `files` in `hub.db` record each one's name, size, type, who added it and when, and its description and comments link them as `files/<file id>/<name>`. Kept while the task is deleted, so restoring it brings them back. Files pasted or dropped into a text not saved yet wait in `tasks/drafts/<draft>/files/`. Those of a pull request's text boxes share the draft `<review>-review` and move, as each text is posted, to the pull request's home: its ticket's folder, or `tasks/reviews/<review>/`. A project's descriptions and updates keep theirs in `tasks/projects/<P-n>/`, an update box's waiting in the draft `<project>-update`. A hosted text links an uploaded file by the host's address, and `hosted_file` entities in `hub.db` say which copy here each is ([Hosted items](#hosted-items)) | File-specific |
| `~/.local/share/agent-hub/tasks/index.json` | Current and deleted tasks and ID counter, as Agent Hub kept them before the data layer: imported once into `hub.db` and no longer written | 2 |
| `~/.local/share/agent-hub/tasks/<id>.jsonl` | Per-task history and record log, as Agent Hub kept it before the data layer: imported once into `hub.db` and no longer written | 2 |
| `~/.local/state/agent-hub/ui-state.json` | Where the user left the app (each repo's open thread and file viewer, the paths open and the bot, the sidebar, pane widths, filters, scroll positions, the window's position, unsent task drafts), as Agent Hub kept it before the data layer: imported once into `hub.db` and no longer written | 11 |
| `~/.cache/agent-hub/agents/<agent>-<cli version>.json` | What each agent offered, as Agent Hub kept it before the data layer; no longer read or written (`hub.db` keeps it now) | 1 |
| `~/.local/state/agent-hub/agents.json` | Supervisor's running-process record | Unversioned |
| `~/.cache/agent-hub/hosted-files/<id>/image.<ext>`, `video.<ext>` | Images and videos other people put in texts on GitHub and Linear, fetched to show here; one that goes is fetched again at the next start | Unversioned |
| `~/.cache/agent-hub/video-stills/<key>.jpg`, `.json` | A video's still and what was found of it, keyed by its path, size and time of change; made again if gone | Unversioned |
| `~/.cache/agent-hub/check-runs/<review>-<head>/` | The files of a pull request's head a check runs in (a plain copy, no `.git`), made for its first run and removed with its last live one; all removed at the app's start | Not versioned |
| `~/.local/share/agent-hub/processes/<id>.log` | A process's raw terminal output, appended as it comes (a restart adds a line saying so); removed 7 days after it was last written | Unversioned |
| `~/.local/state/agent-hub/app.lock` | Held by the running app, with its process ID (in `app.pid` on Windows), so a second launch hands over to it | Unversioned |
| `~/.local/state/agent-hub/logs/` | Rolling application logs | Unversioned |
| `~/.local/state/agent-hub/traces/` | Optional raw session traces | Unversioned |

[`ar_store::durable`](../crates/ar-store/src/durable.rs) writes JSON snapshots
by flushing a temporary file before renaming it into place. Versioned JSON readers
treat a file without a version as version 0, apply the format's migrations, and
set aside malformed or unparseable files with an `.unreadable-<timestamp>` suffix
when the rename succeeds. A file whose version is newer than the one this build writes (left by a
newer build) is read as far as its fields are understood and kept read-only: it's
never written, appended to, compacted or set aside, and the app says so in a
notification.

The threads' records, drafts and waiting messages live in the data layer
([`ar_store::thread_data`](../crates/ar-store/src/thread_data.rs)): a `thread` entity per thread, a
`thread_draft` per message being written (a thread's, or a repo's new thread's) and a
`thread_queue` per thread with messages waiting, each keyed by its repo's path hashed (the name
the threads' folders had, so the import needs no paths). They change only through
`ThreadAction`s (create, save the runner's record, rename, set state, mark done, attach a
workspace and branch, interrupt the threads that were running as the app starts, save a draft,
enqueue, dequeue, hold, release). The runner issues them; the sidebar follows the threads through
a `Live` query, and the message box reads its draft when it opens. The first start with threads in
the hub imports every repo's index (version 0 or 1, or the records in the logs when it's lost),
drafts and queues once, after copying those files to `backup-<date>/`; a file from a newer version
stops the import and the app says which file instead of starting with no threads.

A thread's conversation is a sequence in the data layer: `Tx::put_at` and `Tx::truncate` write an
owner's items by place in the `sequences` table (kind, owner, place, body), and `Reader::seq_len`
and `Reader::seq_range` read a window of them without the rest; a commit is heard as one change of
the owner, however many items it wrote. Each item of a conversation is an `ar_agents::transcript::Item`
there (`transcript_item`), written by `TranscriptAction`s: the items a turn changed, as the
thread's agent's connector (`Actor::Connector`), saved as they change and, while a reply streams,
once a second; and taking a message back (edit and resend) truncates from it, as the operator.
What Agent Hub's own agent is given to go on is a second sequence of the same thread
(`context_entry`, `ar_store::thread_data::StoredEntry`): each entry says which item it belongs to,
is written in the same action as the items, is cut with them, and goes with the thread. A
thread opens with its newest 200 items (`Transcript::offset` says how many come before);
scrolling near the top of what's at hand brings the page before it in front, keeping the chat's
place, and searching or exporting a thread brings it all. A scroll position is kept as the item's
place in the whole conversation, so it comes back whatever is at hand. Measured in a debug build:
a 5,000-item thread's newest 200 read in about 1.5 ms (all of it in about 30 ms), and the app opens
such a thread in about 2 ms; a window of the generic entities table would need an index of its
own, and reading all 5,000 there took longer than from the sequence.

The first start with conversations in the hub imports every thread's log (and conversations kept
before logs) once, a thread at a time, after copying them to `backup-<date>/threads`, with the
lines each couldn't read (cut off by a crash, or of a kind this build doesn't know) beside it as
`<id>.jsonl.unreadable`; a log from a newer version stops it with the data error screen. The
[thread store](../crates/ar-store/src/threads.rs) only reads those files now, and keeps each
thread's scratch folder.

The tasks live in the data layer ([`ar_tasks::data`](../crates/ar-tasks/src/data.rs)): a `task`
entity per task (deleted ones too, with what restoring needs), a `task_entry` per history entry,
the `task_counter`, and a `review` entity per pull request with its `review_counter`, with expression indexes for the board's queries (status, kind of
assignee, repo, parent, last change) and for a task's history.

A repo's folder is `repo` in tools and stored state. Startup data migrations upgrade older
ticket and pull request references, catalog rows, conversation and sidebar state, and settings.
Tools take a repo folder as `repo` and a Linear-style project by name or id as `project`.

#### Projects

A project ([`ar_tasks::projects`](../crates/ar-tasks/src/projects.rs)) is a named group of tickets, as in
Linear: a `project` entity (`p3`, shown as `P-3`) with a name, description, lead, status (backlog,
planned, started, paused, completed, cancelled), start and target dates (`YYYY-MM-DD`) and an
archived flag, with its `project_counter`. It is changed only through `ProjectAction`s (create,
update, archive, restore), which refuse an empty or taken name (among the projects not archived, in any
case) and a start after the target. A ticket has `project: Option<ProjectId>`, one at most, set through
`Edit.project` (or `NewTask.project`), recorded in its history as the field `project`, and refused for
a project that doesn't exist or is archived unless the ticket is already in it. Tickets are found by
project through `Filter.project` and the index `tasks_by_project`. Projects are local for now: a hosted
project (integrations) adds a `remote`, nothing here queues an effect.

A project has milestones ([`ar_tasks::milestones`](../crates/ar-tasks/src/milestones.rs)): a `project_milestone` entity (`m3`, shown `M-3`, numbered by its own counter) with its project, name, description, target date and sort order, changed through `MilestoneAction`s (create, rename, remove; refused on a Linear project, whose milestones come from the pull). A ticket has `milestone: Option<MilestoneId>`, which must be in the ticket's own project (`Edit` refuses a ticket with no project or another project's milestone, and changing the project clears one that doesn't belong), and `estimate: Option<u32>`, checked against the team's scale (`ar_tasks::estimates`) for a Linear ticket. Both are history fields and, on a Linear ticket, `issue.update` effects.

A ticket's labels ([`ar_tasks::labels`](../crates/ar-tasks/src/labels.rs)) are `label` entities (name, colour, `remote`); `Task.labels` holds their ids, `l<n>` for one made here and Linear's own id for Linear's. Local ones are made with `CreateLabel`; a Linear ticket takes only its team's and the workspace's, and its edits are sent as what was added and removed, so one unknown here is left alone.

A project has updates ([`ar_tasks::project_updates`](../crates/ar-tasks/src/project_updates.rs)), as in
Linear: a `project_update` entity (`pu3`, shown as `PU-3`, numbered by one `project_update_counter`) with
its project, author (`Party`), Markdown body, health, `created` and `edited` (unset until it first
changes). It is changed only through `ProjectUpdateAction`s (post, edit, delete), which check the
caller's role and nothing about authorship, and refuse an empty body or an unknown project (an archived
one may be written about). A delete sets `deleted` (the update stays stored, and every reader leaves it out) and `project_update.restore` clears it, which the app's Undo uses. The project's health is its latest update's,
read by `project_updates::health` and shown on the project's page and in the list. No stored shape
changed, so no migration. Nothing is queued for a host yet.

Tickets and projects share the rail's Tickets section. Its sidebar
([`src/ui/tickets_sidebar.rs`](../src/ui/tickets_sidebar.rs)) has the views of
all tickets, then the projects in progress and All projects, which lists every project by tab and name; another
project has a row after them while it's open. The views are
the app's (`task_filters::default_views`: a view's id is stable, its name and filters are the code's) and the saved
ones, each with its own filters, layout and grouping in the `quick_filters` UI state; `task_filters::view_count` says
which rows show how many tickets their view lists. The title bar names the view shown and holds its buttons. A project's page
([`src/ui/projects_page.rs`](../src/ui/projects_page.rs)) has tabs: Tickets, the project's tickets view
(`tickets_view.rs`, the same board and list as All tickets, limited to the project, with its own filters, layout and
scroll); Overview, its name, description and latest update; and Updates. Its properties and milestones are a column
beside every tab. The board's filters have a Project field. Which page shows, the project open, the tab each project
was left on (`ui_state::ProjectTab`) and the list's tab and search are in the saved sidebar state
(`ui_state::TicketsPage`).

What a ticket's work is at has one reading, `WorkspaceView::work_state` (`src/ui/work_state.rs`): the
state of `Task::work_thread` (its planner's thread while the plan is being made, else its worker's),
from the runner when it's loaded, else the saved record. The board's card and the page's Work row
show it. The pill above a bot's message box counts sessions, not tickets, in the same states:
`WorkspaceView::bot_sessions` is every thread that works for the bot (`ThreadRunner::works_for`, or
the saved record's participants) and is at work (`WorkState::at_work`), whatever its ticket's status. Whether a bot works has one reading too,
`WorkspaceView::bot_work` (`src/ui/bot_work.rs`): its own chat's state and how many of those sessions work, not
wait (`Standing::Running`). Its row in Conversations and the hover card of its chat show it. The Work row is there while the ticket is open and has a
thread, so a state takes the last one's place without moving the rows below; details are in its
tooltip, and its end holds Pause or Resume, disabled with the reason when neither applies.

A ticket opens over the page it was opened from ([Pages and their paths](#pages-and-their-paths)): from a project it
leads back to the project's tab, from a view to its board or list, and each view keeps its
filters and scroll positions (the board's columns too). A view also keeps its layout and what it groups by
(`ui_state::ViewGrouping`: status, project, assignee, priority, or milestone in a project); the groups, and the
change that dropping a card on one makes, are in [`src/ui/grouping.rs`](../src/ui/grouping.rs). The tools `project_list`,
`project_get`, `project_create` and `project_update` take a project by its name or id, as do the
`project` parameters of `task_create`, `task_update` (`null` takes a ticket out of its project) and
`task_list`.

**Triage** is a filter, not a status: a ticket in it is in Backlog. `Task::in_triage` is the one rule, for the view, its
count, the page and the tools: a hosted ticket whose `remote_state.kind` is `triage`, or a local one an agent or a bot
made that nobody owns and that has no parent, until `Task.triaged` says someone decided. A move to any status but
Backlog and Blocked sets it, and so does the operator or a bot setting Backlog (`Change::Accepted` in the history). While
a hosted ticket is undecided, `queue_issue` sends its other edits and holds its state back, so blocking it to ask about it
doesn't move it there; no status is ever sent as a triage state. Linear putting the ticket back in Triage clears
`triaged`, and discarding the unsent decision does too.

#### Ticket and pull request keys

A ticket is `AH-155` (Agent Hub) and a pull request `PR-9` wherever (one on GitHub is `repo#123`) people and agents
see or write one: the `Display` of `TaskId` and `PullRequestId`, in the app, notices, tool output
and tool descriptions. Their numbers are what they are. The store keeps the forms from before
keys: `TaskId::key` (`t155`) and `PullRequestId::key` (`r9`) are the ids of their rows, of history
entries (`t155.00000003`), of what other rows say of them, of a ticket's files folder and of the
ref that keeps what a pull request shows (`refs/agent-hub/reviews/r9/head`); serde writes those forms
too. `FromStr` reads `AH-155` and `PR-9` in any case, and the old forms people, agents and
older text still use (`CR-9`, `t155`, `155`, `r9`, and `t12` for the pull request a task id once was): that's
input read at the edge, not a second shape in the domain. The chat links `AH-155` and `PR-9`
bare (a pull request's link is `agent-hub://pull-request/PR-9`), and still links the old forms (`CR-9`, `t155`, `Review r9`, `review:t12`,
`agent-hub://ticket/t155`); no other tracker's key (`WW-9512`) links. The data migration
`2026_12_10_ticket_and_review_keys` renames the old forms in tickets' and pull requests' text, and `2026_12_23_pull_request_keys` turns `CR-9` there into `PR-9`. Every change is a
`TaskAction` for a role, which must be the action's actor: it loads the tasks in its
transaction, runs the `ar_tasks` rules and permission checks on them, and writes back what
changed with its history, or refuses and writes nothing. The app's `TaskBook`
([`src/tasks.rs`](../src/tasks.rs)) applies them as they're asked (so the next step sees the
change at once) and follows the tasks through a `Live` query, which the board, the lists, the
filters, the task page and the pull requests read; a thread's events move its task through the same
actions. Reviewed marks (`reviewed_mark`, by repo) and review drafts (`review_draft`) change
through `ReviewAction`s ([`ar_tasks::reviews`](../crates/ar-tasks/src/reviews.rs)), and
reviewing a pull request is one action that moves it and forgets its draft. The versions'
contents stay in `reviewed/blobs/`.

A ticket's `assignee` is the operator, a bot, or unassigned. Its optional `agent` holds
the agent kind, model and effort. Setting an agent fills any missing party from the caller.
A bot configuring an agent takes ownership unless the operator holds the ticket. An agent is
required to start work in In development. A completed ticket waits on its assignee when
there is someone else to look at it. A pull request starts out waiting on the ticket's assignee and
can have more reviewers added. The board can filter by party and by agent or model, and Waiting on
me follows the party, and the pull requests with the operator among their reviewers.

`task_create` and `task_assign` accept `assignee` (`operator`, `bot:<name>` or
`unassigned`) separately from `agent` (`claude` or `codex`), with optional `model`
and `effort`. The old combined assignment, such as `assignee: "claude:opus"`, gives the
agent to the caller's party. Combined rows are split by the data migration
`2026_12_04_split_task_assignments`, which uses the bot that moved the ticket into development
or the bot that created it, with the operator as fallback. The same conversion runs when
importing legacy files. The data migration `2026_12_04_thread_participants` brings old
executing threads in step with the converted tickets.

The first start with tasks in the hub imports the `tasks` folder (index and logs of every
version, deleted tasks and their restore data included, a log's latest record winning over the
index) and the reviewed marks and drafts once, after copying them to `backup-<date>/`; an
`imported` entity marks each as done, and the files are left as they were, no longer read or
written. A file from a newer version stops its import, so that version's data isn't half read.
