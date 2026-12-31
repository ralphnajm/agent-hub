# Cards in messages

Agents and bots show tickets and pull requests as cards in one of two ways, which look and work the same:

- **The `show_cards` tool** ([`ar_tools::cards`](../crates/ar-tools/src/cards.rs)), whose input is the
  [format](#format) below without `kind` and `fallback`. The cards show where the call is, once it's done, and the call
  has no row. What can't be drawn is refused, so the agent hears why. Its description says when to use it. A bot's
  scripts can't call it, being in no conversation.
- **A fenced block** with the language `agent-hub-cards` in a message, holding one JSON object, drawn where it is in the
  message; the rest of the message stays Markdown. Hub learns this from its prompt (`CARDS_GUIDANCE` in
  `crates/ar-tools/src/mcp.rs`), and conversations from before the tool have it.

The parser, the binding to tickets and pull requests and the actions' rules are GPUI-free, in
[`ar_tasks::widgets`](../crates/ar-tasks/src/widgets.rs); the chat draws them in
[`ui::chat::cards`](../src/ui/chat/cards.rs), for a block as a plugin of the agent's Markdown.

## Data

Following [Local first](architecture.md#local-first):

- **Messages and calls are stored as sent**, block or input and all, in the thread's transcript. Nothing about a
  card is stored apart from them.
- **Cards bind to the local store when they're drawn.** A card naming a ticket (`AH-154`) or a
  pull request (`PR-12`) reads its title, status and review state from the tasks each time the message
  shows, not from what the agent wrote, so it stays right after the work moves on. An item
  naming a ticket but no pull request shows the ticket's. A ticket or pull request that isn't there
  shows the agent's title, muted.
- **Actions are local operations or messages**, never calls to a provider: the same operations
  as the app's own buttons (moving a ticket into development, sending a
  message as the operator).

## Format

```agent-hub-cards
{
  "kind": "work-items",
  "title": "Where things stand",
  "items": [
    {"ticket": "AH-154", "pull_request": "PR-12",
     "facts": [{"label": "Preview", "value": "https://t154.example.com"}],
     "actions": [{"do": "open", "url": "https://t154.example.com", "label": "Try it"}]},
    {"ticket": "AH-160", "facts": [{"label": "Env", "value": "vault"}], "note": "not deployed",
     "actions": [{"do": "start"}]}
  ],
  "actions": [{"do": "reply", "label": "Start the rest", "message": "Start AH-160, AH-157 and AH-159"}],
  "fallback": "Optional Markdown for where cards can't show"
}
```

- `kind`: the widget. Only `work-items` exists; the parser and renderer take more kinds (a
  key/value summary, a choice list, a progress list) as new `Widget` variants.
- `items`: at least one. Each names a `ticket`, a `pull_request`, or both, or else has a `title` of its
  own. `facts` are labelled values; a web address shows as a link. A fact with no value, or a
  dash (`—`), is left out: name a fact after what it holds ("Preview"), not a state. `note` is a short muted line. `actions`: up to 3, more are left out.
- `actions` on the list show below it.
- `fallback`: what shows where cards can't (see below). Without it, the app makes one.

### Actions

A fixed set; an action can't run anything the agent defines. On an item, an action acts on the
item's ticket or pull request unless it names its own (`ticket`, `pull_request`; the older field
`review` still reads). `label` is optional.

| `do` | Takes | What it does | Asks first |
|---|---|---|---|
| `open` | `url` (http or https), `thread`, `pull_request` or `ticket` | opens it | no |
| `start` | a ticket | moves it into development, which starts its agent | no |
| `continue` | a ticket | has its agent go on in the thread working on it (or starts it) | no |
| `reply` | `message` | sends the message to the agent as the operator | no |

An action that changed something shows as done ("Started", "Continued", "Sent") once clicked.
Where the store or the conversation says so, it shows done without being clicked, also after a
restart: a ticket that started, a reply the operator already sent after
the message. An action that can't be taken (the ticket is gone, the pull request is closed) is
disabled, saying why.

There are no verdict actions: a pull request is reviewed on its own screen, and a card's pull request chip opens
it. Saved messages that still hold `approve` or `request_changes` render without them.

## Where cards don't show

- A block that isn't valid JSON, or doesn't follow the format, shows as the code it is with a
  small note saying why it couldn't be shown; never as an error. A block still being written
  shows as code, without the note.
- A kind the app doesn't know shows its `fallback`, or else the code with a note.
- Exports (a thread mentioned in another, as a Markdown file) show each block as its fallback:
  the block's `fallback`, or a line an item (`- AH-154 · PR-12 · Preview: https://…`) with the
  replies it offers.
- `thread_read` gives a call's cards as the same text.
- Search in the chat reads it too, and so do selecting and copying a message.
