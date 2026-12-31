//! How the app itself is used, as daily totals: which screens and tabs are
//! opened, which commands run and how, how the global search ends, and how long
//! the user waits for an agent's first words. It stays in this database.
//!
//! Everything counted is a [`Count`], made only of the names in this file and a
//! duration, so no text, title, path, query or id can get in. The app adds up
//! what happens in a [`Tally`] and writes it now and then ([`Hub::add_app_usage`])
//! straight to a table of its own: not an action, as a count is no change to
//! the user's data and would only fill the action log. Totals go after
//! [`KEEP_DAYS`] ([`Hub::prune`]).

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::ToSpan as _;
use jiff::civil::Date;
use rusqlite::{Transaction, TransactionBehavior, params};

use crate::{Error, Hub, Reader};

/// How many days of totals are kept, today's included.
pub const KEEP_DAYS: i64 = 90;

/// An enum whose every value has a fixed name, the one it's stored and reported by.
macro_rules! named {
    ($(#[$about:meta])* $name:ident { $($(#[$note:meta])* $value:ident = $text:literal,)+ }) => {
        $(#[$about])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name { $($(#[$note])* $value,)+ }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$value,)+];

            pub fn name(self) -> &'static str {
                match self { $(Self::$value => $text,)+ }
            }
        }
    };
}

named! {
    /// A screen, a tab of one, or a panel beside it.
    Place {
        /// The inbox with no entry open.
        Inbox = "inbox",
        /// A ticket, a plan, a pull request or a chat opened from its entry.
        InboxTicket = "inbox.ticket",
        InboxPlan = "inbox.plan",
        InboxPullRequest = "inbox.pull_request",
        InboxChat = "inbox.chat",
        /// What a bot wrote to the inbox, wherever it's opened from.
        InboxPost = "inbox.post",
        Chat = "chat",
        /// The files changed, in the panel beside a chat.
        ChatChanges = "chat.changes",
        /// The file tree, in the same panel.
        ChatFiles = "chat.files",
        /// A file open from a chat.
        ChatFile = "chat.file",
        ChatHistory = "chat_history",
        Bot = "bot",
        BotSettings = "bot.settings",
        NewBot = "new_bot",
        /// The thread of a bot's agent, opened to read.
        WorkerThread = "worker_thread",
        /// A process's output.
        Process = "process",
        TicketsBoard = "tickets.board",
        TicketsList = "tickets.list",
        TicketsDeleted = "tickets.deleted",
        Ticket = "ticket",
        NewTicket = "new_ticket",
        Projects = "projects",
        ProjectTickets = "project.tickets",
        ProjectOverview = "project.overview",
        ProjectUpdates = "project.updates",
        /// Pull requests with none open.
        PullRequests = "pull_requests",
        PullRequestHistory = "pull_requests.history",
        PullRequestOverview = "pull_request.overview",
        PullRequestFiles = "pull_request.files",
        /// Repos with none open.
        Repos = "repos",
        RepoGraph = "repo.graph",
        /// A repo's branches, tags and the rest, in the dropdown beside its name.
        RepoBranches = "repo.branches",
        RepoFile = "repo.file",
        RepoCommit = "repo.commit",
        /// What isn't committed of a file.
        RepoUncommitted = "repo.uncommitted",
        RepoSettings = "repo.settings",
        Documents = "documents",
        SettingsGeneral = "settings.general",
        SettingsAppearance = "settings.appearance",
        SettingsModels = "settings.models",
        SettingsIntegrations = "settings.integrations",
        SettingsTickets = "settings.tickets",
        SettingsKeyboard = "settings.keyboard",
        SettingsStorage = "settings.storage",
        SettingsAbout = "settings.about",
        Terminal = "terminal",
    }
}

named! {
    /// Something the user has the app do that has a shortcut, or is worth knowing the use of.
    Command {
        NewChat = "new_chat",
        FocusMessage = "focus_message",
        NextChat = "next_chat",
        PreviousChat = "previous_chat",
        /// The first to ninth chat, by its number.
        NumberedChat = "numbered_chat",
        /// Finding text in a chat, or in a process's output in its place.
        FindInChat = "find_in_chat",
        /// Finding text in a pull request's changes.
        FindInChanges = "find_in_changes",
        StopAgent = "stop_agent",
        VoiceInput = "voice_input",
        NextPullRequest = "next_pull_request",
        /// Marking an entry of the inbox read or unread.
        InboxRead = "inbox_read",
        InboxDelete = "inbox_delete",
        InboxReadAll = "inbox_read_all",
        InboxDeleteRead = "inbox_delete_read",
        /// Replying under what a bot wrote.
        InboxReply = "inbox_reply",
        Search = "search",
        NewTicket = "new_ticket",
        SearchTickets = "search_tickets",
        FilterTickets = "filter_tickets",
        TicketStatus = "ticket_status",
        TicketPriority = "ticket_priority",
        TicketAssignee = "ticket_assignee",
        /// Running a ticket, or opening the menu that does.
        TicketRun = "ticket_run",
        TicketProject = "ticket_project",
        TicketMilestone = "ticket_milestone",
        TicketLabels = "ticket_labels",
        ToggleSidebar = "toggle_sidebar",
        ToggleTerminal = "toggle_terminal",
        /// Fetching a repo's remotes, not those fetched by themselves.
        Fetch = "fetch",
        /// Finding commits over a repo's graph.
        SearchCommits = "search_commits",
        Shortcuts = "shortcuts",
        Settings = "settings",
    }
}

named! {
    /// How a command was run.
    How {
        Shortcut = "shortcut",
        Button = "button",
        Menu = "menu",
    }
}

named! {
    /// A tab of the global search.
    SearchTab {
        Files = "files",
        Contents = "contents",
        Tickets = "tickets",
        Documents = "documents",
        PullRequests = "pull_requests",
        Conversations = "conversations",
        Projects = "projects",
        Settings = "settings",
    }
}

named! {
    /// Whose words the user waited for.
    Answerer {
        Chat = "chat",
        Bot = "bot",
    }
}

/// One thing that happened, to count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    /// A screen, tab or panel came on screen.
    Opened(Place),
    Ran(Command, How),
    /// The global search closed on `tab`, with a result opened or not.
    Searched {
        tab: SearchTab,
        opened: bool,
    },
    /// The agent's first words, or a question of its, came `after` the user's message.
    Answered {
        by: Answerer,
        after: Duration,
    },
}

/// What a total is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum What {
    Opened,
    Ran,
    Searched,
    Answered,
}

impl What {
    const ALL: [Self; 4] = [Self::Opened, Self::Ran, Self::Searched, Self::Answered];

    fn name(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Ran => "ran",
            Self::Searched => "searched",
            Self::Answered => "answered",
        }
    }
}

/// The most seconds of each group of waits, and its name; longer ones are [`LONGEST_WAIT`].
/// An average alone would hide a few long waits among many short ones.
const WAITS: [(u64, &str); 5] =
    [(2, "up_to_2s"), (5, "up_to_5s"), (15, "up_to_15s"), (60, "up_to_1m"), (300, "up_to_5m")];
const LONGEST_WAIT: &str = "over_5m";

/// Every group of waits, shortest first.
pub fn waits() -> impl Iterator<Item = &'static str> {
    WAITS.iter().map(|(_, name)| *name).chain([LONGEST_WAIT])
}

fn wait_group(after: Duration) -> &'static str {
    WAITS.iter().find(|(most, _)| after <= Duration::from_secs(*most)).map_or(LONGEST_WAIT, |(_, name)| name)
}

type Key = (What, &'static str, &'static str);

impl Count {
    /// What it adds to: of what, the name counted, and the way it went.
    fn key(self) -> Key {
        match self {
            Self::Opened(place) => (What::Opened, place.name(), ""),
            Self::Ran(command, how) => (What::Ran, command.name(), how.name()),
            Self::Searched { tab, opened } => {
                (What::Searched, tab.name(), if opened { "result_opened" } else { "closed" })
            }
            Self::Answered { by, after } => (What::Answered, by.name(), wait_group(after)),
        }
    }
}

/// How often something happened, and the milliseconds it took in all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Sum {
    count: i64,
    millis: i64,
}

impl Sum {
    fn add(&mut self, other: Self) {
        self.count = self.count.saturating_add(other.count);
        self.millis = self.millis.saturating_add(other.millis);
    }
}

/// Counts by day, added up in memory until they're written.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tally(BTreeMap<(Date, Key), Sum>);

impl Tally {
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Adds `count`, which happened on `day` as the user's clock has it.
    pub fn add(&mut self, day: Date, count: Count) {
        let millis = match count {
            Count::Answered { after, .. } => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
            _ => 0,
        };
        self.0.entry((day, count.key())).or_default().add(Sum { count: 1, millis });
    }

    /// Adds all of `other`, such as what couldn't be written.
    pub fn absorb(&mut self, other: Self) {
        for (key, sum) in other.0 {
            self.0.entry(key).or_default().add(sum);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A total over a range of days.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Total {
    pub what: What,
    pub name: String,
    /// The way it went: a [`How`], `result_opened` or `closed`, or a group of [`waits`]; empty for a place.
    pub way: String,
    pub count: i64,
    /// The milliseconds waited in all, for [`What::Answered`].
    pub millis: i64,
}

impl Hub {
    /// Adds `tally` to the days' totals, in one write.
    pub fn add_app_usage(&self, tally: &Tally) -> Result<(), Error> {
        if tally.is_empty() {
            return Ok(());
        }
        let mut conn = self.writer();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for ((day, (what, name, way)), sum) in &tally.0 {
            tx.execute(
                "INSERT INTO app_usage (day, what, name, way, count, millis) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT DO UPDATE SET count = count + excluded.count, millis = millis + excluded.millis",
                params![day.to_string(), what.name(), name, way, sum.count, sum.millis],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// Forgets the totals older than [`KEEP_DAYS`] on `today`.
pub(crate) fn prune(tx: &Transaction<'_>, today: Date) -> Result<(), Error> {
    let oldest = today.saturating_sub((KEEP_DAYS - 1).days());
    tx.execute("DELETE FROM app_usage WHERE day < ?1", [oldest.to_string()])?;
    Ok(())
}

/// The totals of the days `from` to `to`, both included.
pub fn totals(read: &Reader<'_>, from: Date, to: Date) -> Result<Vec<Total>, Error> {
    let mut statement = read.conn.prepare(
        "SELECT what, name, way, sum(count), sum(millis) FROM app_usage WHERE day BETWEEN ?1 AND ?2
         GROUP BY what, name, way ORDER BY what, name, way",
    )?;
    let rows = statement.query_map([from.to_string(), to.to_string()], |row| {
        let what: String = row.get(0)?;
        let what = What::ALL.into_iter().find(|known| known.name() == what);
        Ok(what.map(|what| (what, row.get(1), row.get(2), row.get(3), row.get(4))))
    })?;
    let mut totals = Vec::new();
    for row in rows {
        let Some((what, name, way, count, millis)) = row? else { continue };
        totals.push(Total { what, name: name?, way: way?, count: count?, millis: millis? });
    }
    Ok(totals)
}

/// The first day with a total, if any.
pub fn first_day(read: &Reader<'_>) -> Result<Option<Date>, Error> {
    let day: Option<String> = read.conn.query_row("SELECT min(day) FROM app_usage", [], |row| row.get(0))?;
    day.map(|day| day.parse().map_err(|err| Error::Corrupt(format!("app usage of {day}: {err}")))).transpose()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use jiff::civil::date;

    use super::*;

    fn found(hub: &Hub, from: Date, to: Date) -> Vec<(String, String, i64, i64)> {
        let totals = hub.read(|read| totals(read, from, to)).unwrap();
        totals.into_iter().map(|total| (total.name, total.way, total.count, total.millis)).collect()
    }

    fn row(name: &str, way: &str, count: i64, millis: i64) -> (String, String, i64, i64) {
        (name.into(), way.into(), count, millis)
    }

    #[test]
    fn counts_add_up_by_day_without_touching_the_action_log() {
        let hub = Hub::in_memory().unwrap();
        let heard = hub.subscribe();
        let (monday, tuesday) = (date(2026, 12, 28), date(2026, 12, 29));
        let mut tally = Tally::new();
        let board = Count::Opened(Place::TicketsBoard);
        tally.add(monday, board);
        tally.add(monday, board);
        tally.add(monday, Count::Ran(Command::NewTicket, How::Shortcut));
        tally.add(monday, Count::Ran(Command::NewTicket, How::Menu));
        tally.add(monday, Count::Searched { tab: SearchTab::Tickets, opened: true });
        hub.add_app_usage(&tally).unwrap();
        // Written again later: the same day's rows grow, and another day has its own.
        let mut later = Tally::new();
        later.add(monday, board);
        later.add(tuesday, board);
        hub.add_app_usage(&later).unwrap();
        assert_eq!(
            found(&hub, monday, monday),
            [
                row("tickets.board", "", 3, 0),
                row("new_ticket", "menu", 1, 0),
                row("new_ticket", "shortcut", 1, 0),
                row("tickets", "result_opened", 1, 0),
            ]
        );
        assert_eq!(found(&hub, tuesday, tuesday), [row("tickets.board", "", 1, 0)]);
        assert_eq!(found(&hub, monday, tuesday)[0], row("tickets.board", "", 4, 0));
        assert_eq!(hub.read(first_day).unwrap(), Some(monday));
        // Neither an action nor news to anyone.
        let actions =
            |read: &Reader<'_>| Ok(read.conn.query_row("SELECT count(*) FROM actions", [], |row| row.get(0))?);
        assert_eq!(hub.read::<i64>(actions).unwrap(), 0);
        assert!(heard.try_recv().is_err());
    }

    #[test]
    fn days_counted_under_a_name_thats_gone_still_read() {
        let hub = Hub::in_memory().unwrap();
        let day = date(2026, 12, 28);
        let sql = "INSERT INTO app_usage (day, what, name, way, count, millis) VALUES (?1, 'opened', 'chat.ticket', '', 4, 0)";
        hub.writer().execute(sql, [day.to_string()]).unwrap();
        assert_eq!(found(&hub, day, day), [row("chat.ticket", "", 4, 0)]);
    }

    #[test]
    fn waits_are_grouped_and_added_up() {
        let hub = Hub::in_memory().unwrap();
        let day = date(2026, 12, 28);
        let mut tally = Tally::new();
        for millis in [900, 2_000, 2_001, 400_000] {
            tally.add(day, Count::Answered { by: Answerer::Chat, after: Duration::from_millis(millis) });
        }
        hub.add_app_usage(&tally).unwrap();
        assert_eq!(
            found(&hub, day, day),
            [row("chat", "over_5m", 1, 400_000), row("chat", "up_to_2s", 2, 2_900), row("chat", "up_to_5s", 1, 2_001)]
        );
    }

    #[test]
    fn totals_go_after_ninety_days() {
        let hub = Hub::in_memory().unwrap();
        let today = date(2026, 12, 28);
        let mut tally = Tally::new();
        for ago in [0, 89, 90, 200] {
            tally.add(today.saturating_sub(ago.days()), Count::Opened(Place::Chat));
        }
        hub.add_app_usage(&tally).unwrap();
        let noon = jiff::tz::TimeZone::system().to_timestamp(today.at(12, 0, 0, 0)).unwrap();
        hub.prune_at(noon.as_second()).unwrap();
        assert_eq!(hub.read(first_day).unwrap(), Some(date(2026, 9, 30)));
        assert_eq!(found(&hub, date(2026, 1, 1), today), [row("chat", "", 2, 0)]);
    }

    #[test]
    fn what_couldnt_be_written_is_kept_for_the_next_time() {
        let day = date(2026, 12, 28);
        let mut tally = Tally::new();
        tally.add(day, Count::Opened(Place::Chat));
        let mut since = Tally::new();
        since.add(day, Count::Opened(Place::Chat));
        since.absorb(tally);
        let mut both = Tally::new();
        both.add(day, Count::Opened(Place::Chat));
        both.add(day, Count::Opened(Place::Chat));
        assert_eq!(since, both);
    }

    #[test]
    fn no_two_values_share_a_name() {
        fn distinct(names: impl Iterator<Item = &'static str>) {
            let names: Vec<_> = names.collect();
            assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len(), "{names:?}");
        }
        distinct(Place::ALL.iter().map(|place| place.name()));
        distinct(Command::ALL.iter().map(|command| command.name()));
        distinct(SearchTab::ALL.iter().map(|tab| tab.name()));
        distinct(waits());
    }
}
