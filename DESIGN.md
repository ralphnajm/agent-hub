# Design

How Agent Hub looks, moves and speaks. Every screen follows this; when code and this
document disagree, one of them is a bug.

## Feel

**Calm grey, one blue.** The window is a flat, opaque slate grey, and panels are a step lighter.
Blue is the only hue the chrome uses; other colors mean something (success, warning, danger).

**Negative space.** A screen has one focal point and room around it. Space separates groups
before borders or backgrounds do. When in doubt, remove.

**Quiet text.** Labels name things; they don't explain them. Text appears only when it tells
the user something they can't see.

**Zed-like precision.** Dense where the user works (conversation, diffs), calm where they
decide (setup, empty states). Flat, sharp edges, no ornament.

## Color

Dark comes first. All values live in the theme (`themes/agent-hub.json`); code never
hard-codes a color.

The tables give the dark theme and its light counterpart, with their token in the theme file.

### Layers

| Layer | Use | Dark | Light | Token |
|---|---|---|---|---|
| Base | the window, content, lists | `#282c33` | `#f7f8fa` | `background` |
| Surface | title bar, sidebar, panels, group boxes | `#2f343e` | `#eef0f4` | `title_bar`, `sidebar`, `muted` |
| Raised | secondary buttons, chips, the message box | `#363c46` | `#e4e8ee` | `secondary`, `accent` |
| Overlay | menus, popovers, dialogs | `#2f343e` | `#ffffff` | `popover` |

Hover, press and selected are three steps of the text's color over whatever they lie on: 5%, 9% and 12% in dark, 4%, 7%
and 10% in light (`ui::parts::Selectable`). Selected is also medium weight and stays as it is under the pointer; muted
text on it is a step closer to the text's color (`muted_ink`). The keyboard adds a 1px ring in the accent inside the
bounds, and nothing else does: a click never brings blue. Checked is said with a check, not by the fill alone.

### Ink

| Use | Dark | Light | Token |
|---|---|---|---|
| Content, names, primary labels | `#dce0e5` | `#1f2430` | `foreground` |
| Metadata: paths, versions, timestamps | `#abb1be` | `#5a6372` | `muted.foreground` |
| Hairlines between layers | `#3b404a` | `#d5dae2` | `border` |
| Input borders | `#464b57` | `#c6ccd6` | `input.border` |

### Accent and meaning

| Name | Dark | Light | Use |
|---|---|---|---|
| Accent (`primary`) | `#74ade8` | `#2f6fd6` | primary actions, focus ring, links, running state |
| Accent hover / pressed | `#88baec` / `#5f9bd8` | `#3f7fe6` / `#255fbe` | |
| Accent tint (`list.active`) | `#74ade8` at 12% | `#2f6fd6` at 12% | what's picked in a menu or a table of gpui-component |
| Success | `#a1c181` | `#2f8f5b` | done, added lines |
| Warning | `#dec184` | `#b7861c` | asks for permission, modified |
| Danger | `#d07277` | `#c9404f` | failed, removed lines, destructive actions |

Text on the accent is `primary.foreground` (`#1b1e23` dark, white light). Meaning colors are for icons, small text and thin borders;
never for fills: the work panel's bar has no color but its state's icon and count, and its button is the accent when
it's the user's turn (**Merge**, **Approve**, **Review**).

The lanes of a repo's commit graph take the theme's `chart.1` to `chart.5` in turn: data colors, which
tell one line from the next and carry no status. Nothing else in the chrome uses them.

### Code

Code is highlighted wherever it shows (files, diffs, pull requests, code blocks, tool output), all
through one highlighter (`ar-syntax`, colored in `ui::syntax`), in the theme's
`highlight.syntax` colors: keywords magenta, functions blue, types cyan, strings green,
numbers and constants amber, comments muted and italic; variables and punctuation keep the
text color. Every color reads on the code background and on the added and removed line
tints, which stay as they are underneath. Unknown languages, very large files and very long
lines show plain.

## Telling layers apart

- Layers differ by tint and a hairline border, not by shadow. Only what floats over the page (menus,
  popovers, dialogs) casts one.
- The window is opaque. Nothing in the app is see-through or blurred.

## Space

- The steps (`ui::sizes::space`), the same at any text size: 0 between rows; 4 between paired glyphs, tabs, a label
  and its detail; 8 from an icon to its label, between related controls and stacked cards; 12 inside cards and
  editors; 16 inside panels and between blocks; 24 for page margins and between sections; 32 between large groups and
  at the top of a page to read; 48 or more around what's centered on an empty page. The shared parts take no half
  steps; a test fails on them.
- Whoever holds two things owns the gap between them, once. Center by the line, not by padding a glyph.
- Row heights (`ui::sizes::RowHeight`): 32 for a heading, a control or a menu's row, 36 for a row of a sidebar or a
  property, 40 in a list, 60 with a second line, 28 in a preview, 48 for a setting and 64 with a line under its name. They grow by what their lines do with larger text.
  Compact density makes the sidebar's 32 and the list's 36, and takes nothing from text, controls or two-line rows.
- A page to read is one column, at most 720px wide, centered, with lines under ~80 characters. Lists, boards and diffs
  take the whole width.
- Before the first message the window is almost empty: the message box in the middle and the
  agent's mark above it. Nothing else competes.

## Type

- The system UI font; monospace (the theme's mono font) for paths, commands, branches and code.
- **Text is never smaller than 12px.** The scale (`ui::sizes::Text`, from the theme's typography
  tokens): 12 (`Xs`) only for a few secondary labels such as badges, times and keyboard hints;
  14 (`Sm`) for the interface; 16 (`Base`) for the conversation and the message box; 20 (`Xl`) for titles.
  18 (`Lg`) isn't for new screens. Weights: 400, 500 for labels, 600 for titles. Nothing bolder.
- What a text is gives its size, line height and weight at once (`.typeset(Type::…, cx)`): `Meta` 12/16, `Count` 12/16
  medium; `Body` 14/20, `Label` 14/20 medium (buttons, what's selected, sidebar and property headings, card titles),
  `Section` 14/20 semibold; `Prose` 16/24, `EmptyTitle` 16/24 medium, `ProseSection` 16/24 semibold; `Title` 20/28
  semibold. A heading or a property's name is never 12px, and nothing changes size as it's selected.
- The theme's base font size is at least 16px; gpui-component sizes its widgets from it.
- Size text only with `.text(Text::…, cx)`. Never GPUI's `text_xs()`/`text_sm()`/… (they scale
  with the base size) or a hard-coded `text_size`. A test fails on them.
- Sentence case everywhere. No all-caps, no title case.

## Shape and elevation

- Radius: the theme's `radius` (4) for controls (buttons, inputs, chips) and `radius.lg` (6) for
  cards, the message box and dialogs; full for icon buttons, people's avatars and agent marks. A
  bot's avatar is a rounded square, its corners a quarter of its size.
- Borders are 1px hairlines, between panes and around inputs, not between ordinary rows. What has the keyboard gets a
  1px accent ring inside its bounds, or the accent as its border where it has one, so nothing moves.

## Bot avatars

A bot is told from a person by its shape, and from other bots by its tile: a rounded square
(corners ¼ of its size) filled with one of the theme's blue, green, yellow, magenta, cyan or
red, with a 3×3 pattern of square cells in the background color, the left and right columns
mirrored and 4 to 7 cells filled. No border or shadow. The cells are whole device pixels with
equal margins (at 16px: 4px cells, 2px margin). Never smaller than 16px; 24px in the chat
list, 40px on its settings page. A picture takes the same shape. This small solid fill says who,
and carries no status. One component draws every party (`ui::avatar::party_avatar`); the robot
icon stands only where no particular bot is meant.

## Icons

- **One set: [Phosphor](https://phosphoricons.com)** 2.1.1, in its regular weight; the filled weight
  only for the rail's open section and the App tab's large play. Name icons with `ui::icons::IconName` and draw them with
  `icon(name, IconSize::…)`. To add one, copy its SVG, unchanged, to `assets/icons/phosphor/` and
  name it in `ui/icons.rs`. gpui-component's own widgets get theirs from the same set, by the table
  there. No hand-drawn SVGs, emoji or text glyphs as icons. Tests fail on an icon outside the set,
  not drawn like it or not used, and on a widget's icon that has none.
- **One thing, one icon**, picked by what it means: a repo is the bookmarked book (a folder is only a
  folder), tickets the board, a project the cube, triage the parting arrows, a pull request its
  arrows, or the turned-back arrow when changes were requested, the merge when merged and the crossed
  circle when closed. Priorities are bars, more for higher, and the warning triangle for Urgent.
- **Statuses read without color**, at 14px: a dashed circle (Backlog), an empty one (To do), one with
  dots (Planning), a half-filled one (In development), one struck through (Blocked), an eye (In
  review), a check (Done) and a cross (Cancelled). Work under way elsewhere is the half-filled circle
  too.
  **Never smaller than 14px.** The scale (`ui::sizes::IconSize`): 14 (`Sm`) beside small text
  and in compact buttons, 16 (`Md`) beside body text, 20 (`Lg`) leading a row, 24 (`Xl`) as a
  screen's mark. Size icons with `.size(IconSize::….px())`; buttons no smaller than `.small()`,
  never `.xsmall()`.
- The app's mark (`assets/icons/app/mark.svg`, `ui::assets::app_mark`) is an A of three connected nodes, one
  color, the text color in the app. It sits at 16px beside the app's name in the title bar and is the app icon.
- A model shows its provider's logo (`ui::assets::provider_icon`), and so does the work that runs on it on Hub; an
  agent's tab in a picker, and work on Claude Code or Codex, show the agent's (`assets/icons/agents/`, `ui::assets::agent_icon`). In the brand's color, or the text
  color when the brand is monochrome. The only colors outside the theme.
- A hosted item shows its host's logo (`assets/icons/hosts/`, `ui::assets::host_icon`), monochrome in the muted
  text color at 14px (`ui::host_mark::host_mark`), before its key on rows. On the item's page it's a row of its
  properties with the logo and the key (`host_row`), which opens it on the host, never in the title bar. A local item has none, but a local pull request that can be
  published has **Publish to GitHub** in that row's place and height (`publish_row`), muted as an empty property is.
- A private comment, one that stays in Agent Hub on an item of a host, has the lock and "Private" after its time, muted
  12px (`ui::privacy::private_mark`), whoever wrote it; where a narrow row quotes one, the lock alone. The box of a
  comment on such an item has a ghost button beside the + with where it goes, the host's logo and name or the lock and
  "Private" (`ui::privacy::choice`), as wide either way. A local item has neither.
- Every icon-only button has a tooltip naming its action.

## Motion

- Hover and press: 120ms. Things appearing and leaving: 200ms. Layout changes, such as the
  message box moving from the middle to the bottom: 450ms, ease-out quint.
- Motion explains a change of place; it never decorates. No bounce, no loops except progress
  indicators.
- Nothing moves under the pointer without the user causing it.
- **Reserve space.** A control or status that comes and goes keeps its place while it's away.
- **Streaming text never re-wraps.** Its width and what's above it are the same from the first word to the last.
- **Lists keep their order** while anything in them is working; only the user's actions and a finished turn move a row.
- **The working circle** (`ui::work_circle`) shows that an agent works, in place of spinners: the status circle, as
  large and as thick as the status icons, in the accent. Its outline turns into an oval, a rounded triangle or a
  rounded square and settles back to a circle, 1.6s each. It moves alike for all work, and the word beside it, where
  there is one, says what the agent does ("Searching", "Editing"). Waiting for the user is the still circle in the
  warning color. When work ends, it settles in 200ms into the icon of where it stands, in the same place and size.
  With Animations off it's the still half-filled circle, the sign for work under way. It moves at 30 frames a second,
  not the display's rate, as each frame draws the window again, and not at all out of sight or in a window in the
  background.
- **Running**: while the agent works, the message box's edge takes a quiet accent color; a tool call waiting for permission has a warning edge. Nothing travels around them.

## Interaction

- **The whole thing is the target.** A card, row or chip responds across its whole area: clicking
  an agent's card toggles its checkbox, clicking a bot's row opens its conversation. Controls inside it
  stop the click from reaching the card.
- Every interactive element has hover, pressed, focus-visible and disabled states. The pointer
  becomes a hand over anything clickable that isn't a button.
- Targets are at least 28px tall; icon buttons are 28×28.
- Keyboard first: everything is reachable with Tab in reading order; Enter does the primary
  action, Escape dismisses, Space toggles.
- Direct manipulation over dialogs: drop and paste files where they're used, remove with one
  click. Undo instead of confirming; confirm only what can't be undone.
- **No transient inline status text.** An action's outcome is said in the status bar, its progress is the control's own state (loading, disabled), and nothing appears or disappears inline in a way that shifts the layout. A validation message tied to a field while it's invalid, and the screen's own data (an empty state, a status), stay inline.
- **Toolbars have a narrow form.** Say what gives way first, and test at 900px. Text never overlaps.
- **Loading shows what was there before,** or nothing, for the first 200ms; never a loading label.
- **The status bar says what has happened,** not what is still pending (`ui::outcomes`): in its free left part, 12px in,
  a 16px icon, one 14px line and Undo or another button, 28px tall. Nothing floats over the page, the plans' usage on the
  right doesn't move, and the keyboard stays where it is. One shows at a time and the next waits: 4 seconds, 8 with a
  button or a warning, longer while the pointer or the keyboard is on it.
- **An error stays until it's dismissed.** The line opens all of it. What comes after still has its turn, and trying
  again with success takes the failure away. A slip put right where it was made (a missing name) is a warning, which goes.
- **Undo is always Ctrl+Z too,** where no text has the keyboard. Outcomes are announced to screen readers, errors at once.
- A disabled control says why on hover, unless the reason is in plain sight.
- The conversations list shows state at a glance. In a chat, a bar above the composer shows when the thread is done, and the composer holds the model picker.

## Copy

- Name, don't explain. A label is a noun or a verb: "Agents", "Add repo", "Send".
- Helper text only when it changes a decision, in one line. No step counters, no welcome prose.
- Errors say what happened and what to do: "Claude Code isn't signed in. Run `claude` to sign
  in."
- **One word for each thing:** chat, ticket, pull request, bot; and "3m ago" in a sentence, "3m" alone in a row.
- Address the user as "you" only when needed; never "please", never exclamation marks.
- Placeholders are short prompts, not instructions.

| Instead of | Write |
|---|---|
| "Step 1 of 2" | progress dots |
| "Ask it to inspect code, explain output or make a change." | — |
| "Ask Claude Code anything; paste or drop files and images" | "Message Claude Code" |

## Components

- **One of each, shared by every screen** (`ui::parts`): one selected row (`Selectable`), one breadcrumb (`ui::breadcrumbs`), one properties column (`property_column`), one page of settings (`settings_page`, `SettingRow`), one message box (`message_box`, `send_button`).
- **Sidebar** (`sidebar_heading`, `heading_button`, `SidebarRow`), the same in every section: 8px under the bar and
  16px between sections. A heading is muted 14px medium, 32px high, 12px in, with a 28px **+** at its end when it makes
  something. A row is inset 4px and starts with a 24px slot for its icon, avatar or disclosure arrow, so every title
  starts 44px in, 16px further for each level of a tree. What opens onto rows of its own is led by its arrow, in place
  of an icon. Counts and state end the title's line, 12px from the edge. A second line, muted 12px, says where or what,
  and ends with the time; a row without one has the time after its title. An unread row, in the inbox and in Conversations, has a semibold title and a dot
  in its left inset. A count says how many there are, always muted. Renaming puts a field over the title. Nothing in a row moves as it's hovered, selected, read or
  renamed.
- **Selected, hovered and focused** are told apart: what's open has the selected fill and medium text, also while the
  keyboard is elsewhere; the row under the pointer has the lighter fill; the ring is only where the keyboard is, once
  it's used, never from a click. What's open always has a row to mark: a project that isn't in progress gets one after
  All projects while it's open.
- **Tabs** (`Tabs`): labels, or icons with a tooltip, with a count after them where there's something to count, 28px
  high in a group of 32, 4px apart, no outlines. One that can't be shown yet is dimmed, and its tooltip says why. The one shown has the selected fill. The keyboard is on the group as
  a whole, and the arrows move between them. A tab is as wide shown as not. One that closes keeps a 28px slot for its ×.
  A row of them never wraps: those there's no room for are in **More** at its end, which takes the name and the × of the
  one shown.
- **Properties column**: on the page's own color with a line to its left, 280px wide unless it's resized. 24px at the
  top and between sections, each under a muted 14px medium heading; text starts 16px in. Simple facts share one
  heading, **Properties**, and are rows of 36px: the name, muted and 88px wide, then its value, which is cut short
  first (`fact`). What says by itself what it is, a person or a branch in a list, is a row led by its mark
  (`property_row`). A list of several has a **+** at the end of its heading (`property_list`).
- **Ticket page**: title, description, files, documents, subtasks, activity and message box share one left edge, 24px in;
  rows reach 8px past it for their fill. In the properties, its pull request comes first, a line with the icon of its
  state, the title and the time, those before it folded under it; everything else about it is in its hover card. Then the
  status with Run, how the work is going, and what it ran on. A fact that isn't set isn't there: **Add property**, the
  last row, has the rest and opens the picker in place. Only the assignee and the repo show unset, as work waits for
  them. Once the ticket has work, a branch or a pull request, they're the first tab of its **work panel**; without any
  the column has no bar and no tabs. In one column the properties, or the panel's tabs, come between the subtasks and the
  activity. Delete is in the "…" menu, and the key is copied in the path.
- **Ticket activity**: a line is who, what and when, with the day and time on hover. What one action wrote is one line:
  "started it" opens onto the rest, and a pull request's line says it moved the ticket. The newest outcome is a card like
  a comment, by whoever recorded it. A comment's replies are on its card, oldest first, a hairline between them, and the
  card ends with a quiet "Leave a reply…" line. A click opens the box in place: the text starts where the line's words
  were, with the message box's row under it, and the card's edge is the accent while it has the keyboard. Left empty, it
  closes.
- **Lists and boards don't say what their group says.** A ticket under a status, priority, assignee or project doesn't
  repeat it, nor do those in Triage say they have no status yet. A missing value is blank, not "None", and a count of
  none isn't there. Neither has a search field: Ctrl+F and / open the global search on its tickets, while filters stay.
- **Board**: cards are 260px wide, 8px apart and 24px from the next column's, with the column's name level with their
  titles and a **+** at its end. A card (Surface, radius 6, `selectable_card`) is 12px inside: its title, medium, in up
  to two lines, 8px, then its key and marks at 12px with the repo at the end, and under them its project and labels. The
  assignee is their face alone, named by its tooltip and for screen readers; so is the model, by its logo. Where a
  dragged card would land has the drag color inside its edge (`drop_ring`).
- **Ticket list**: rows of 40px in columns that line up in every group: key, title, its marks and labels at the title's
  far end, assignee, project, repo, priority, time. Keys start under the group's name, with the host's mark in a slot
  before them where a ticket has one. As it narrows, the time goes first, then the repo, the project and the assignee's
  name; the key, the title and the face stay.
- **Triage row**: at its end, its assignee to pick, then **Backlog**, **To do** and **Cancel** in words. Under 800px of list they
  are one **Decide** menu.
- **Projects list**: tabs, then a table of 40px rows: name, health, lead, target, tickets and status. As it narrows, the
  status goes first, which the icon says too, then the lead, the tickets and the target. An empty tab has no headings.
- **Project page**: its tabs with their counts, and at the end of their row what the tab makes: a **+** for a ticket in the
  project on Tickets, **Post update** on Updates. On Overview, title and description share one left edge, 12px apart, and
  Latest update is there once there's one. An update is flat, 16px from the next: the icon of its health, its author,
  the time and a "…" menu, and its text 8px under. In the properties, status, health, lead, start and target are rows by
  name, also while they aren't set.
- **A date** is written "Jan 5, 2026", never as digits alone, and always beside what it's the date of.
- **Settings** (the app's, a repo's, a bot's): one column of 720px at most with 24px margins, 32px from the top. Its
  title, headings, names, fields and controls all start and end at the same two edges; only a row's fill, where it has
  one, reaches 8px past them. No boxes and no lines between rows.
  - **Row** (`SettingRow`): the name on the left (14px), its control at the right edge, 16px apart. What it holds, such
    as a path or a count, follows the name in muted text and is cut short first. A control there's no room for beside
    its name, as a field's under 560px, goes under it, 8px below. **Back to the default** is beside the name.
  - A line under the name (muted 12px) only says what changes the choice (what signs in where, what a restart does,
    where a secret is kept) or how it stands. The rest of what a setting does is for the search, whose results show it.
  - **Group** (`settings_group`): a 16px semibold heading, 32px over it (16 when compact), with a **+** at its end when
    something can be added. An empty one without a **+** isn't shown, nor is a heading over a single row that says the same.
  - **Either-or** choices, up to three, are one control (`Segments`): the choices side by side on one track, the chosen
    one filled. More go in a menu.
  - A path is short, from home and with its middle left out rather than its last folder; its tooltip has all of it, and a
    click copies that (`path_text`). What removes or deletes the whole thing is last on the page.
- **Usage** (`ui::usage_meter`): a meter for each period of a plan, with "45% used · resets 14:30" over it, the same in
  Settings and the status bar's popover. When the reset has passed, it says when the usage was read instead.
- **Title bar** (Surface, 40px): the path to the page on the left; what's done to the page, its panel toggle and the
  window controls on the right. Icons are 16px, and buttons have 32px square hit areas. It is the only bar.
- **Breadcrumbs** (`ui::breadcrumbs`): the way back is the breadcrumb in the title bar, never an arrow in the page.
  The path starts where the user came from ("Hubie › AH-467 › PR-12"), and Escape goes one step back. Each crumb is
  plain 14px text at normal weight, 4px from the arrows between them, muted, the last in the foreground color; a link
  changes color on hover and has no underline. The first has its section's icon or the bot's avatar, the others none.
  A ticket, pull request or document is its key alone, as its title heads its page; a process, file or thread is its
  name. Over 4 crumbs (3 where the main area is under 720px) the middle ones fold into a "…" menu, and the last is cut
  short last.
- **Nothing opens beside a chat.** A ticket, pull request, document, process or file opens over the whole main area,
  with its own columns. Only the list of files stays beside a file opened from a chat.
- **Message box** (Surface, radius 6, input border): the same in a chat, a ticket and a pull request. 12px inside, at
  least 88px high: the text, with attachments and references as chips in it, then a row with **+** on the left and a
  round 32px accent **Send** on the right, off while there's nothing to send, with its keys in its tooltip and never
  beside it. A comment's says "Leave a comment…". The accent edge says it has the keyboard, or that the agent works.
  Beside **+**, a regular chat's repo chip shows "repo · branch". Before the first message it opens a searchable menu
  of repos (No repo and Add repo… included); a repo opens its checkout and a new worktree where available in the same
  popover, with a back row. After sending, it opens the folder. A bot's conversation has none.
- **Navigation rail** (Surface, 52px): Inbox first, then Conversations and Tickets, profile and Settings at the
  bottom. Only the Inbox has a badge, which counts its unread entries: what's new is said there, but for a chat's reply, which is only
  the dot on the chat's row. Its section sidebar is a list, with **+** on the heading of what the
  section makes; Ctrl+P is what searches. In Tickets, which makes two things, each heading has its own **+**, and the
  title bar has one only while the sidebar is hidden.
- **Find bar** (Ctrl+F: a chat, a process's output, a pull request's files): searching within a page is this
  floating bar, never a field that's always there. It floats over the page's top right corner and moves nothing as it comes and goes:
  the field, "3 of 12", previous, next and close. Enter and Shift+Enter step, Escape closes it and gives the keyboard
  back. Matches are marked in the warning color, the current one stronger.
- **Global search** (Ctrl+P): what finds things across the app, over any screen, 640px wide with 12 rows of 32px. A tab per
  kind, in a fixed order; those there's no room for are in **More** at the end, which takes the name of the one
  shown. Showing a tab moves none of the others, and Tab goes through all of them. It finds whatever a list's own search
  does, closed, archived and deleted things included, said at the end of their row. What has the words typed comes
  first in a title, then anywhere else, then what only has the letters. A chat found by its text shows that text, marked,
  in place of its details. In a pull request's Files, the files it changes come first, under its key.
- **Process page**: the state, address and folder over a terminal whose first line is the command. **Follow output** floats over
  its end while it's scrolled up. Stop and Restart are here, in the title bar, not on the rows of the Processes list.
- **App tab** (a chat's right panel, and the work panel of a pull request and a ticket): before the first start, a round play button of 64px over the command it runs, a menu
  with the others and a field for one's own; with none found, the field stands there and play is off. From then on, a row
  of 40px with a dot, its name over the same menu, and its address at the end, over the output. Restart and Stop are at
  the end of the tabs' row, and play takes Stop's place once it ended; the output stays. The tab's icon is in the success
  color while it runs and in danger's once it failed, so the other tabs say so without a word. What the agent runs is
  under the output, a row of 40px each with the robot. Where a name and its
  address don't both fit, the address is its port alone (`:3000`), with all of it in its tooltip. With nothing to run,
  such as once a pull request is merged, the tab is off and says why. Under a page's text it's 360px high.
- **Someone else's code** asks before it runs, "Run Grace Hopper's code?", with their face in the icon's place, or "Run code
  that may not be yours?" with the play icon. One line says why it matters: "It can use your files and accounts."
  Under it is what's agreed to, a row of 36px each: the commit with its short id, then up to five files it changes that
  decide what runs, with their lines. The keyboard is on Cancel.
- **Processes list**: what runs, then what failed since the app started, with a danger dot. A row is
  its name, then its address, or how long it has run if it has none. The heading counts those that run.
- **Upcoming**: a row is the automation's name and when it runs next ("Tomorrow 09:00 · repeats"), or what it waits for.
  Its popover adds what it does, the schedule in words ("Custom schedule" when there are none, never a cron line) and the
  runs left of a loop that has a count.
- **Run** (a ticket's page): a ghost button with a play icon at the end of the status row, there only while there's
  something to run. A bot's ticket starts at once, and the tooltip names the model. Another opens a menu whose first
  row says what Enter does ("Run with Claude Opus 5.6"), then the providers; models, **Older models** and efforts are each
  a step behind a row, with a back row on top. A model is named by its own name, never as a default, and it's no property
  of the ticket: **Ran on** says what ran, under the agent's state, once it has.
- **Work panel** (`ui::work_panel`, 280px wide unless it's resized): where a piece of work stands and what to do next.
  - **Bar** (44px): the state's icon in its color, a number where it counts something, and faces: those it waits on,
    else who asked. At the right edge the one thing to do next, 28px high, and the "…" menu with the rest, **Close**
    last. The state in words, and what's behind it, is the icon's tooltip, and nowhere on the page. With nothing for the
    user to do there's no button, and its place stays empty. The bar is as high in every state, and nothing in it moves.
  - **Merge** for the work of the user's agents and their own, **Approve** for someone else's. Merge is one click. What
    goes past something, **Merge anyway**, or can't be taken back, **Close** and merging someone else's, asks first
    ("Merge PR-12 into main anyway?") with the keyboard on Cancel.
  - What's off in the menu says why on a second line, muted 12px.
  - **Tabs** (44px): icons, **Details**, **Changes** with a count, **Checks**, whose icon and color are how the checks
    went, and **App**. What's done to the tab shown ends their row. A check is a row of 36px: its state, its name, how long it took, and an arrow that opens
    its log under it, or its page on GitHub.
  - Where the page has no room for it, or it's hidden, the bar's state, button and menu are in the title bar, the button
    in a place as wide for every word. Under 720px of main area its tabs come under the page's text, but for a pull
    request's Files, which keeps it beside the diff.
  - **In a chat** it's over the tabs of the right panel, 420px wide: **Changes** with a count, **Checks**, **App** and
    **Files**. After its icon the bar has the pull request's key, which opens it, or the branch while there's none, with
    **Create PR**. Nothing is approved or merged here: in place of those is **Review**, which opens the pull request on
    its files. Before the first message, and while nothing changed, there's no bar and the tabs are at the top. Hidden,
    its state, key, button and menu are in the title bar.
  - **On a ticket** it's the properties column: **Details**, which has them, **Changes** with a count, whose totals end the
    tabs' row, **Checks** and **App**. Its bar is a chat's: the key or the branch, **Create PR**, and **Review** in place of what
    approves or merges. A file in Changes opens in the pull request, or before there's one as it is in the agent's
    folder. **Run**, in Details, starts the agent. In the title bar the "…" menu is the ticket's too, under a line, and
    says what it closes: **Close PR-12**, then **Delete**.
  - **Changes** lists all the work since the branch left its base, rows of 32px: a file, one with a plus or one with a
    minus in the color of the change, its name and folder, a 6px warning dot while it isn't committed, and its lines in
    two columns that line up. Under a hairline are the commits on their line, with their age. The totals end the tabs'
    row, and go first where it's narrow. **On a pull request's page** it's the list of files to review, without the
    commits: a viewed file is dimmed to half, the comments still open on it are a chat icon and their number, which stay
    undimmed, and the dot is the accent, for one changed since it was viewed. Files opens on this tab, and the Overview
    gets back the one it had.
- **Pull request page**: its title, in up to two lines, over one bar of 44px that is the same on Overview and
  Files and never wraps: the tabs and the branches ("main ← work"). What only Files uses, an eye with the files viewed
  ("1/5") and the diff's layout, is at its end. The totals are the panel's. The branches go to the properties, as
  **Branch** and **Into**, where the bar is under 600px. The work panel is beside both tabs, from the top, and lists the
  files: nothing else is beside the diff. What only the properties do, **Open the chat**, **Link to ticket** and
  **Publish to GitHub**, is
  in the "…" menu while they're away. A comment's writer, time and text share one surface. Side by side, a file that's only added or
  only removed is one column over the whole width. **Publish to GitHub** asks first. Its row says
  "Publishing…" and then the key on GitHub, and nothing under it moves. A reviewer is a name, with their answer once they gave one.
- **Pull request rows**: the title, then its key, time, repo and ticket. The state shows only where the list's heading
  doesn't say it.
- **Commit graph** (Repos, a repo's History tab): rows of 28px with the lanes (14px each, at most 10, or 5
  where it's narrow; the ones beyond share the last, dotted), the names on the commit as chips (two at
  most, then "+3"), its subject, author, time and short id. The author goes first as the room narrows,
  then the id. The commit checked out is a ring, and the branch checked out an accent chip.
  Uncommitted changes are the top row, a ring too, with a dotted line down the first lane to the commit checked out.
  The search field is a row over it, with **Path** beside it. What it finds takes the graph's place, in rows like the history column's (56px), each with the commit's id.
- **History column** (Repos, beside a file or its diff): a commit is its title (14px), and under it in muted 12px who
  made it, face and name, with the time at the right edge. Rows are 60px, so there's more room between commits than
  inside one, and the one open is marked as in the graph. The id is on the tab and in the row's tooltip.
- **A repo's tabs** (Repos): the shared tabs, each led by its icon, in a row of 36px: History, the commit graph, which is
  always first and doesn't close, then the files and diffs opened. The history column's heading is as tall, so one line
  runs under both.
- **A file's header** (Repos, and a file opened from a chat) is one row of 40px (`file_header`), the only place with its
  path: its name, then its folder in muted text, which gives way first. At its end is how it shows, Diff or File and the
  layout, as shared tabs; then the ways to the changed files before and after, whose arrows stay in place from file to
  file. Under 500px its buttons are icons and its place among the changes ("2 of 5") goes. A diff's has its fold before
  the name, and after it what became of the file, its lines added and removed, and **Show in graph**. The diff under it
  has no header of its own.
- **Document page**: beside the text, the properties column with its versions, rows of 60px, and the tickets that link it,
  which aren't there while none does.
- **Hover card** (Popover, 344px, 12px inside, 4px from its link and 12px from the window's edge): everything starts on
  one left edge. On top its key, or what it is where it has none, and at the right its state, an icon in its color and the
  word, never in a box. Then its title (14px medium), its facts in the property column's 88px names and rows of 28px
  (`preview_fact`), at most two lines of its text, and when it changed. A fact that isn't set isn't there, and a ticket's
  has no model. A pull request among them is "PR", so that no name wraps.
- **A person's card** is the hover card with their face (24px) beside the name, then a row of 28px for each account and
  address, led by the host's logo or an @ in a slot as wide as the face. An account is its address in Linear and its login on
  GitHub; a closed one is muted. A row that can be split off ends with **Not them**, and **Same person as…** is the last row.
  Its picker opens in the card's place, as wide and from the same corner, with an address or login at the end of each row.
  A face or name with a card has no tooltip as well. A bot has none.
- **A commit's details** (author, time, id, how many files; not its parents, which the graph shows) are muted 12px
  wherever they show, ids in mono;
  its title and the names of files are 14px.
- **Repos header**: the repo's icon and name, one button that opens its settings; apart from it, the branch
  checked out over a searchable dropdown, and how it stands to its upstream; at the end, when the remotes were
  fetched, with Fetch, while the graph shows. The branch gives way first as the room narrows, and what comes from
  Git keeps its place.
- **Inbox list**: an entry is a sidebar row with a second line. It's led by the face of who did it (20px); then the
  subject's title with its status icon at the end, and under it its key, what happened and the time. A chat has its
  title, or its bot's name, with a chat icon, and no key: "Asks you: Which color?". A chat's reply isn't listed. Actions are in the
  … menu over the list and each row's context menu, never on the row. Several are selected with Ctrl+click and Shift+click:
  each has the selected fill, and the open one a thin muted outline, whether it's selected or not. There are no
  checkboxes and no bar of actions: the context menu says how many it acts on ("Mark 3 as read"), and nothing moves. What a bot wrote has its own title: "Time Watcher · Update". What's deleted has Undo in the status bar.
- **What a bot wrote** (its page): one column of 760px as a ticket's text, with the title, then who, its kind and the time,
  and the text 8px under, flat as a project's update. The replies look the same, 24px apart, and the message box ends
  them. How the last reply stands ("Maily is working", "Maily is paused until 14:30", "Maily was deleted") is muted at the
  left of the box's bottom row, which is always there, so nothing moves as it changes.
- **Pull requests list**: a sidebar row with a second line, led by the icon of its state: title and open threads, then
  key, repo and time. The heading says who it waits on, so the row doesn't. In the history it also has its ticket, who
  asked for it and how it ended.
- **Beside the inbox** the page is in one column where the main area is under 720px: its properties come under its text
  (a ticket's over its activity),
  and the title bar has no toggle for them.
- **Conversations list**: a heading per section, **Bots** then **Chats**. A bot row is
  its avatar, name and one mark: a "Needs you" badge, the working circle while it works, or
  a pause icon while a usage limit holds it. A bot or chat that replied while the user looked elsewhere is an unread row
  until it's opened. The threads
  of its workers aren't listed, and links to them open their tickets. A chat row is its state mark (the working circle while running), title, and under it the repo (and
  the branch or worktree when it isn't the default) and its time. No grouping by
  repo. **History** is pinned below the list and opens the full history page. Its rows show the
  conversation title, repo, agent, date and a one-line message excerpt. Secondary actions on
  active chats live in context menus.
- **A bot works** while its own turn runs, a command of its runs in the background or any of its agents works,
  and every place that shows its state says so alike (`bot_work`): the same circle, with "Working", "2 agents working"
  or "Working · 2 agents working" in its tooltip. The pill above its message box counts its agents alone, with the same number.
  Agents that wait (on a review, the bot, the user or a usage limit) don't move it. What needs the user comes
  first, and the pause icon shows only when nothing of the bot's works.
- **Conversation**: one column of 720px at most, as wide as the message box. Yours are the bubbles at the right, at
  most 80% of the column, 12px and 8px inside; the agent's words have none. Nobody's name is above them: the title bar
  has it. Only who isn't one of the two, the app or another agent, is named.
- **The space between two things in it is decided once** (`ui::chat::rhythm`), by what they are, and kept above the
  later: 24px between speakers (16 when compact), 12 between what follows in one turn, 8 from a row of work or a notice
  to the words after it, 0 between notices. What shows nothing takes no room. The end keeps the row that says what the
  agent does, blank once it's done, and a bar over the message box (Paused, Retrying) takes its room from there, so
  nothing moves as a turn starts, streams or ends.
- **What waits or works shows once.** The agent's question is only in the message box's place while it's there, a usage
  limit only in the Paused bar, and a thought or a call that runs only as its step. The conversation has the record once
  the question is answered, and the limit's error when the bar goes and the agent didn't go on.
- **A notice**, what the app or another agent told this one, is a muted 14px line of 32px with a 16px icon: "Automation ·
  Check in", "npm test ended · Exited (0)", or who wrote and their first words. The whole line opens to all of it.
- **Questions** take the message box's place while the agent waits on them (Raised, radius 6,
  a warning edge): the question's header and progress dots, the question, then its options as
  rows (number key, radio or checkbox, label, muted description; selected rows in the accent at
  15%), with the user's own answer as the last row. Rows are 36px, or 60 with a description. Back, Skip, and Next (Send
  on the last) below. The box is as tall for each question as for the tallest, and the options scroll past half the
  window. The conversation keeps a read-only record of each question and its answer.
- **Worked row**: a turn's thoughts and tool calls, with what the agent said between them, fold into one
  muted 14px line of 32px above its reply: a list icon, "Worked for 1m 12s · 8 tools", and a chevron; the whole row
  opens and closes it. Open, the steps are 32px, 4 apart, and hang in order off a hairline under the icon, starting
  where its words do. A shell command is its mark and the command, without "Ran" or the shell's name. While the
  turn runs it reads "Working… · 3 tools" with only the latest step under it. What waits on the user, the
  questions asked and pull request cards stay outside it. In a bot's own chat, a turn on a
  notice is the notice's row alone, from its start: "Automation · Check in · Worked for 5s · 2 tools". It opens to the
  notice's text, then all the bot did and said.
- **Selectable card** (Raised): mark, name, one line of muted metadata, and its checkbox; the
  accent border when selected.
- **Chip** (Raised, radius 4): icon or thumbnail, a name, and an × that appears on hover.
- **Buttons**: one primary (accent fill) for each decision; the others next to it neutral, the rest ghost, and
  danger's color for what destroys. Icon buttons are round.
- **Empty state** (`ui::empty::empty_state`): centred, at most 320px wide: a muted 24px icon, 12px, what's missing
  (16px medium), and only where it helps, 8px under it, one line (14px) or one action. No section headers above an
  empty section.
