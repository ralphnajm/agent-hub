//! A ticket's history as its page tells it: what starting work wrote is one line, the newest outcome
//! shows in full where it was recorded, and each pull request has a line where it was opened or
//! linked. Only what's shown: the entries stay as they're stored, and as `task_get` answers them.

use std::collections::{BTreeMap, BTreeSet};

use ar_tasks::data::HistoryEntry;
use ar_tasks::history::{Cause, Change, Field};
use ar_tasks::replies::root;
use ar_tasks::{Actor, PullRequest, Status, Task};

/// Entries this many seconds apart can be of one action.
const AT_ONCE: i64 = 60;

/// One line, or card, of the activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line<'a> {
    Entry(&'a HistoryEntry),
    /// Work started, with all that starting it wrote.
    Started {
        by: &'a Actor,
        /// The entry that says so.
        start: &'a HistoryEntry,
        entries: &'a [HistoryEntry],
    },
    /// What the work ended with, in full, by whom and when unless nothing says.
    Outcome {
        text: &'a str,
        entry: Option<&'a HistoryEntry>,
    },
    PullRequest {
        review: &'a PullRequest,
        by: &'a Actor,
        at: i64,
        how: How,
        /// The move of the ticket that came with it.
        moved: Option<&'a HistoryEntry>,
    },
}

/// How a pull request came to the ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    Opened,
    /// It was there before, and was then linked to the ticket.
    Linked,
}

impl How {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Linked => "linked",
        }
    }
}

/// A ticket's `history` without the replies whose comment is in it, and those by that comment, oldest first: they
/// show under it, wherever they fall in the history.
pub fn threads(history: Vec<HistoryEntry>) -> (Vec<HistoryEntry>, BTreeMap<u64, Vec<HistoryEntry>>) {
    let first: BTreeSet<u64> = history.iter().filter(|row| root(row) == Some(row.n)).map(|row| row.n).collect();
    let mut replies: BTreeMap<u64, Vec<HistoryEntry>> = BTreeMap::new();
    let mut rest = Vec::new();
    for row in history {
        match root(&row).filter(|to| *to != row.n && first.contains(to)) {
            Some(to) => replies.entry(to).or_default().push(row),
            None => rest.push(row),
        }
    }
    // Pulled ones come in any order.
    for replies in replies.values_mut() {
        replies.sort_by_key(|row| row.entry.at);
    }
    (rest, replies)
}

/// The activity of `task`, oldest first, from its `history` and its pull requests `reviews`.
pub fn lines<'a>(task: &'a Task, history: &'a [HistoryEntry], reviews: &[&'a PullRequest]) -> Vec<Line<'a>> {
    let outcome = task.outcome.as_deref().filter(|outcome| !outcome.trim().is_empty());
    let recorded = outcome.and_then(|outcome| {
        let last = history.iter().rfind(|row| matches!(row.entry.change, Change::Set { field: Field::Outcome, .. }))?;
        matches!(&last.entry.change, Change::Set { to, .. } if to.as_str() == Some(outcome)).then_some(last)
    });
    // A merge says the same in a comment too, which is then what shows.
    let said = recorded.zip(outcome).is_some_and(|(row, outcome)| {
        history.iter().any(|other| {
            other.entry.at == row.entry.at
                && matches!(&other.entry.change, Change::Comment { text, .. } if text == outcome)
        })
    });

    let mut opened: Vec<Line<'a>> = reviews.iter().map(|review| came(task, history, review)).collect();
    let moved_with = |opened: &[Line<'a>], n: u64| {
        opened.iter().position(|line| matches!(line, Line::PullRequest { moved: Some(row), .. } if row.n == n))
    };

    let mut lines = Vec::new();
    let mut at = 0;
    while let Some(row) = history.get(at) {
        // One that moved nothing comes after what was there when it was opened.
        while let Some(index) = opened.iter().position(|line| {
            matches!(line, Line::PullRequest { at, moved: None, .. } if at < &row.entry.at) && !lines.is_empty()
        }) {
            lines.push(opened.remove(index));
        }
        if let Some((by, start, entries)) = startup(&history[at..]) {
            lines.push(Line::Started { by, start, entries });
            at += entries.len();
            continue;
        }
        if let Some(index) = moved_with(&opened, row.n) {
            lines.push(opened.remove(index));
        } else if let Some((text, true)) = outcome.map(|text| (text, recorded == Some(row))) {
            if !said {
                lines.push(Line::Outcome { text, entry: Some(row) });
            }
        } else {
            lines.push(Line::Entry(row));
        }
        at += 1;
    }
    lines.append(&mut opened);
    if let (Some(text), None) = (outcome, recorded) {
        lines.push(Line::Outcome { text, entry: None });
    }
    lines
}

/// What starting work wrote, if `rows` begins with it: the model it was given, its chat, the start and
/// the move to In development, each at most once, in any order, with nothing between them. One entry
/// alone is no more than its own line.
fn startup(rows: &[HistoryEntry]) -> Option<(&Actor, &HistoryEntry, &[HistoryEntry])> {
    /// Which of them `change` is.
    fn part(change: &Change) -> Option<usize> {
        Some(match change {
            Change::Set { field: Field::Agent, .. } => 0,
            Change::Linked { executing: true, .. } => 1,
            Change::Started { .. } => 2,
            Change::Status { to: Status::InDevelopment, cause: None, .. } => 3,
            _ => return None,
        })
    }
    let first = rows.first()?;
    let mut seen = [None; 4];
    let mut count = 0;
    for row in rows {
        let Some(part) = part(&row.entry.change).filter(|_| row.entry.at - first.entry.at <= AT_ONCE) else { break };
        if seen[part].is_some() {
            break;
        }
        seen[part] = Some(row);
        count += 1;
    }
    let start = seen[2].filter(|_| count > 1)?;
    let same_chat = match (&start.entry.change, seen[1].map(|row| &row.entry.change)) {
        (Change::Started { thread }, Some(Change::Linked { thread: linked, .. })) => thread == linked,
        _ => true,
    };
    let entries = &rows[..count];
    // The app starts what someone else asked for.
    let by = entries.iter().map(|row| &row.entry.actor).find(|actor| **actor != Actor::App);
    same_chat.then(|| (by.unwrap_or(&start.entry.actor), start, entries))
}

/// How, when and by whom `review` came to `task`. A pull request doesn't say when it was linked: the
/// move of the ticket that linking brought does.
fn came<'a>(task: &Task, history: &'a [HistoryEntry], review: &'a PullRequest) -> Line<'a> {
    let brought = |row: &&HistoryEntry| matches!(&row.entry.change, Change::Status { cause: Some(Cause::ReviewRequested { review: id }), .. } if *id == review.id);
    let first = history.iter().find(brought);
    if review.linked_from.is_some() || review.created < task.created {
        // An agent asking for a review again moves it as well, which links nothing.
        let linked = first.filter(|row| !matches!(row.entry.actor, Actor::Agent { .. } | Actor::Bot { .. }));
        if let Some(row) = linked {
            let (by, at) = (&row.entry.actor, row.entry.at);
            return Line::PullRequest { review, by, at, how: How::Linked, moved: Some(row) };
        }
    }
    let (by, at) = (&review.created_by, review.created);
    let moved = first.filter(|row| row.entry.actor == *by && (row.entry.at - at).abs() <= AT_ONCE);
    Line::PullRequest { review, by, at, how: How::Opened, moved }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_agents::AgentKind;
    use ar_tasks::{
        AgentChange, AgentSpec, Assignee, Edit, NewPullRequest, NewTask, Op, PullRequestId, Role, TaskId, Tasks,
        ThreadRef,
    };

    const TICKET: TaskId = TaskId(1);

    fn thread(id: &str) -> ThreadRef {
        ThreadRef { repo: "/work/demo".into(), id: id.into() }
    }

    fn agent() -> Role {
        Role::Agent { thread: thread("chat") }
    }

    /// A ticket with what happened to it.
    struct Told {
        tasks: Tasks,
        history: Vec<HistoryEntry>,
    }

    impl Told {
        fn new() -> Self {
            let mut told = Self { tasks: Tasks::default(), history: Vec::new() };
            let new = NewTask {
                title: "Greet".into(),
                repo: Some("/work/demo".into()),
                assignee: Assignee::operator(),
                ready: true,
                ..NewTask::default()
            };
            told.op(&Role::Operator, Op::Create(new), 0);
            told
        }

        fn op(&mut self, role: &Role, op: Op, at: i64) -> &mut Self {
            let applied = self.tasks.apply(role, op, at).unwrap();
            for (task, entry) in applied.entries {
                self.push(task, entry);
            }
            self
        }

        fn push(&mut self, task: TaskId, entry: ar_tasks::history::Entry) {
            let n = u64::try_from(self.history.len()).unwrap();
            self.history.push(HistoryEntry { task, n, entry });
        }

        fn set_model(&mut self, model: &str, at: i64) -> &mut Self {
            let spec = AgentSpec { kind: AgentKind::Hub, model: Some(model.into()), effort: None };
            let agent = AgentChange::Set(Some(spec));
            self.op(&Role::Operator, Op::Assign { id: TICKET, assignee: None, agent }, at)
        }

        fn start(&mut self, at: i64) -> &mut Self {
            self.op(&Role::Operator, Op::Start { id: TICKET, thread: thread("chat") }, at)
        }

        fn comment(&mut self, text: &str, at: i64) -> &mut Self {
            self.op(&Role::Operator, Op::Comment { id: TICKET, text: text.into() }, at)
        }

        fn outcome(&mut self, text: &str, at: i64) -> &mut Self {
            let edit = Edit { outcome: Some(Some(text.into())), ..Edit::default() };
            self.op(&agent(), Op::Edit { id: TICKET, edit }, at)
        }

        fn ask_review(&mut self, title: &str, at: i64) -> &mut Self {
            let review = NewPullRequest { title: title.into(), ticket: Some(TICKET), ..NewPullRequest::default() };
            self.op(&agent(), Op::RequestReview { review, texts: BTreeMap::new() }, at)
        }

        /// The activity, a word or a few for each line.
        fn said(&self) -> Vec<String> {
            let mut reviews = self.tasks.earlier_reviews_of(TICKET);
            reviews.extend(self.tasks.review_of(TICKET));
            let who = |actor: &Actor| match actor {
                Actor::Operator => "you".to_owned(),
                Actor::Agent { .. } => "agent".to_owned(),
                other => format!("{other:?}"),
            };
            lines(self.tasks.get(TICKET).unwrap(), &self.history, &reviews)
                .into_iter()
                .map(|line| match line {
                    Line::Entry(row) => crate::ui::task_detail::describe(&row.entry.change),
                    Line::Started { by, entries, .. } => format!("{} started it ({})", who(by), entries.len()),
                    Line::Outcome { text, entry: Some(row) } => format!("{}'s outcome: {text}", who(&row.entry.actor)),
                    Line::Outcome { text, entry: None } => format!("outcome: {text}"),
                    Line::PullRequest { review, by, how, moved, .. } => {
                        let moved = if moved.is_some() { " and moved it" } else { "" };
                        format!("{} {how:?} {}{moved}", who(by), review.title)
                    }
                })
                .collect()
        }
    }

    #[test]
    fn replies_go_with_their_comment_oldest_first_and_leave_the_rest_as_it_was() {
        let mut told = Told::new();
        told.comment("Which way?", 100).comment("Another", 150).start(200);
        let reply = |to: u64, text: &str| Op::Reply { to, op: Box::new(Op::Comment { id: TICKET, text: text.into() }) };
        // The later one first, as a pull can bring them, and one to a comment that isn't here.
        told.op(&agent(), reply(1, "Right"), 400).op(&agent(), reply(1, "Left"), 300);
        told.op(&agent(), reply(99, "Alone"), 500);
        let before = told.history.len();
        let (rest, replies) = threads(std::mem::take(&mut told.history));
        let text = |row: &HistoryEntry| match &row.entry.change {
            Change::Comment { text, .. } => text.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(replies.keys().collect::<Vec<_>>(), [&1]);
        assert_eq!(replies[&1].iter().map(text).collect::<Vec<_>>(), ["Left", "Right"]);
        assert_eq!(rest.len(), before - 2);
        told.history = rest;
        assert_eq!(told.said(), ["created the ticket", "commented", "commented", "you started it (4)", "commented"]);
    }

    #[test]
    fn starting_work_is_one_line() {
        let mut told = Told::new();
        told.set_model("sol", 100).start(100);
        assert_eq!(told.history.len(), 5, "{:?}", told.history);
        assert_eq!(told.said(), ["created the ticket", "you started it (4)"]);
    }

    #[test]
    fn a_comment_or_another_change_between_keeps_them_apart() {
        let mut told = Told::new();
        told.set_model("sol", 100).comment("Go", 100).start(100);
        assert_eq!(told.said(), ["created the ticket", "changed the model", "commented", "you started it (3)"]);
        let mut told = Told::new();
        told.set_model("sol", 100);
        told.op(&Role::Operator, Op::SetStatus { id: TICKET, status: Status::Backlog, comment: None }, 100);
        told.start(100);
        assert_eq!(
            told.said(),
            ["created the ticket", "changed the model", "moved it to Backlog", "you started it (3)"]
        );
    }

    #[test]
    fn a_model_set_long_before_the_start_is_its_own_line() {
        let mut told = Told::new();
        told.set_model("sol", 100).start(100 + AT_ONCE + 1);
        assert_eq!(told.said(), ["created the ticket", "changed the model", "you started it (3)"]);
        // One set twice right before: the last is the start's.
        let mut told = Told::new();
        told.set_model("sol", 100).set_model("luna", 101).start(101);
        assert_eq!(told.said(), ["created the ticket", "changed the model", "you started it (4)"]);
    }

    #[test]
    fn each_start_has_its_line_by_whoever_asked_for_it() {
        let mut told = Told::new();
        told.start(100);
        // A model alone, or a move alone, is no start.
        told.set_model("luna", 500);
        for (at, actor, change) in [
            (900, Actor::Operator, Change::Status { from: Status::InReview, to: Status::InDevelopment, cause: None }),
            (900, Actor::App, Change::Started { thread: thread("chat") }),
            (901, Actor::App, Change::Started { thread: thread("chat") }),
        ] {
            told.push(TICKET, ar_tasks::history::Entry { at, actor, change });
        }
        assert_eq!(
            told.said(),
            ["created the ticket", "you started it (4)", "changed the model", "you started it (2)", "started it"]
        );
    }

    #[test]
    fn only_the_newest_outcome_shows_in_full_where_it_was_recorded() {
        let mut told = Told::new();
        told.start(100).outcome("First go.", 200).outcome("It greets.", 300).comment("Thanks", 400);
        let said = told.said();
        assert_eq!(said[2..], ["recorded the outcome", "agent's outcome: It greets.", "commented"]);
    }

    #[test]
    fn an_outcome_nothing_recorded_comes_last() {
        let mut told = Told::new();
        told.start(100).outcome("It greets.", 200).comment("Thanks", 300);
        told.history.retain(|row| !matches!(row.entry.change, Change::Set { field: Field::Outcome, .. }));
        assert_eq!(told.said()[2..], ["commented", "outcome: It greets."]);
    }

    #[test]
    fn an_outcome_taken_back_is_a_line() {
        let mut told = Told::new();
        told.start(100).outcome("It greets.", 200);
        let edit = Edit { outcome: Some(None), ..Edit::default() };
        told.op(&Role::Operator, Op::Edit { id: TICKET, edit }, 300);
        assert_eq!(told.said()[2..], ["recorded the outcome", "removed the outcome"]);
    }

    #[test]
    fn a_merge_that_says_it_in_a_comment_says_it_once() {
        let mut told = Told::new();
        told.start(100);
        told.op(&Role::App, Op::WorkMerged { id: TICKET, outcome: "Merged into main as abc".into() }, 200);
        assert_eq!(told.said()[2..], ["commented", "moved it to Done"]);
    }

    #[test]
    fn opening_a_pull_request_and_the_move_it_brings_are_one_line() {
        let mut told = Told::new();
        told.start(100).ask_review("Greet the demo", 200).comment("Looking", 300);
        assert_eq!(told.said()[2..], ["agent Opened Greet the demo and moved it", "commented"]);
    }

    #[test]
    fn one_opened_without_a_move_is_where_it_was_opened() {
        let mut told = Told::new();
        // In Backlog, a pull request moves nothing.
        told.comment("Before", 100).ask_review("Greet the demo", 200).comment("After", 300);
        assert_eq!(told.said(), ["created the ticket", "commented", "agent Opened Greet the demo", "commented"]);
    }

    #[test]
    fn one_from_before_was_linked_by_whoever_moved_the_ticket() {
        let mut told = Told::new();
        told.start(100).ask_review("Greet the demo", 200);
        let mut review = told.tasks.review(PullRequestId(1)).unwrap().clone();
        review.linked_from = Some(thread("other"));
        let task = told.tasks.get(TICKET).unwrap().clone();
        // Its own agent's move linked nothing.
        assert!(matches!(came(&task, &told.history, &review), Line::PullRequest { how: How::Opened, .. }));
        let last = told.history.last_mut().unwrap();
        last.entry.actor = Actor::Operator;
        last.entry.at = 900;
        let Line::PullRequest { by, at, how, moved, .. } = came(&task, &told.history, &review) else { panic!() };
        assert_eq!((by, at, how, moved.is_some()), (&Actor::Operator, 900, How::Linked, true));
    }
}
