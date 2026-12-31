//! What happens to tickets, reviews, threads and the rest as the events bots' automations wait for
//! (`ar_store::automation_events`), found from the changes to the data as they're written ([`observe`]), and
//! the names in a trigger's filters as the ids those are matched by.

mod documents;
mod projects;
pub(crate) mod pull_requests;
#[cfg(test)]
mod rest_tests;
mod sign_ins;
mod tickets;

use ar_data::{Entity as _, Hub};
use ar_store::automation_events::{
    Event, PEOPLE, THREAD_ASKED, THREAD_FAILED, THREAD_FINISHED, THREAD_PAUSED, one_line, quoted,
};
use ar_store::automations::Trigger;
use ar_store::bots::Bot;
use ar_store::mcp::McpState;

use crate::connection::Connection;
use crate::data::HistoryEntry;
use crate::documents::DocVersion;
use crate::model::Verdict;
use crate::people::Person;
use crate::project_updates::ProjectUpdate;
use crate::projects::{Project, ProjectId};
use crate::pull_request::PullRequest;
use crate::remote::Remote;
use crate::{Actor, Party, Status, Task, Tasks, ThreadRef};

/// Something that happened longer ago than this isn't news when it's first seen, such as what an old pull request
/// that now involves the user has been through. In seconds.
const NEWS_FOR: i64 = 24 * 3600;

/// What [`observe`] reads the events from.
const OBSERVED: &[&str] =
    &[HistoryEntry::KIND, PullRequest::KIND, ProjectUpdate::KIND, DocVersion::KIND, Connection::KIND, McpState::KIND];

/// Has every change to `hub`, whoever makes it, raise its events with it. Once, after what converts or imports
/// data from before: none of that is news.
pub fn observe(hub: &Hub) {
    hub.observe(OBSERVED, |tx, touched| {
        tickets::observe(tx, touched)?;
        pull_requests::observe(tx, touched)?;
        projects::observe(tx, touched)?;
        documents::observe(tx, touched)?;
        sign_ins::observe(tx, touched)
    });
}

/// What happened in a thread. None of it is in the data layer, so the app says it as it happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InThread<'a> {
    /// Its agent ended a turn.
    Finished,
    /// Its turn failed, or its agent did, with this error.
    Failed(&'a str),
    /// The agent's usage limit paused it.
    Paused,
    /// Its agent asks this question.
    Question(&'a str),
    /// Its agent waits for permission to use this tool.
    Permission(&'a str),
}

/// What events and triggers name, as the app knows it.
#[derive(Debug, Clone, Copy)]
pub struct Known<'a> {
    pub tasks: &'a Tasks,
    pub people: &'a [Person],
    /// The bots in use.
    pub bots: &'a [Bot],
}

/// The id events have for `actor`.
fn who(actor: &Actor) -> String {
    match actor {
        Actor::Operator => "operator".into(),
        Actor::Bot { id } => format!("bot:{id}"),
        Actor::Agent { thread } => format!("agent:{}", thread.id),
        Actor::App => "app".into(),
        Actor::Person { id } => format!("person:{id}"),
        Actor::Host { host } => format!("host:{}", host.key()),
    }
}

fn party(party: &Party) -> String {
    match party {
        Party::Person { .. } if party.is_operator() => "operator".into(),
        Party::Person { id } => format!("person:{id}"),
        Party::Bot { id } => format!("bot:{id}"),
    }
}

fn host(remote: Option<&Remote>) -> String {
    remote.map_or("local", |remote| remote.host.key()).into()
}

/// The status as events and the task tools name it.
fn status(status: Status) -> String {
    serde_json::to_value(status).ok().and_then(|name| name.as_str().map(str::to_owned)).unwrap_or_default()
}

fn verdict(verdict: &Verdict) -> &'static str {
    match verdict {
        Verdict::Approved => "approved",
        Verdict::ChangesRequested => "changes_requested",
        Verdict::Chose(_) => "chose",
        Verdict::Commented => "commented",
        Verdict::Merge => "merge",
        Verdict::Closed => "closed",
    }
}

fn ticket_keys(task: &Task) -> Vec<String> {
    std::iter::once(task.id.to_string()).chain(task.aliases.iter().cloned()).collect()
}

/// The keys a `review:` filter finds it by, besides the one it shows: its id, and the key a local
/// one had before it was `PR-3`, which automations still name.
fn review_keys(review: &PullRequest) -> Vec<String> {
    let former = (!review.id.is_hosted()).then(|| format!("PR-{}", review.id.number()));
    std::iter::once(review.id.to_string()).chain(former).collect()
}

impl Known<'_> {
    /// `actor` as a sentence for a bot names them.
    fn name(&self, actor: &Actor) -> String {
        match actor {
            Actor::Operator => "the user".into(),
            Actor::Bot { id } => {
                self.bots.iter().find(|bot| bot.id == *id).map_or_else(|| id.clone(), |bot| one_line(&bot.name, 60))
            }
            Actor::Agent { thread } => format!("the agent of thread {}", thread.id),
            Actor::App => "Agent Hub".into(),
            // Their name is whatever they call themselves on the host.
            Actor::Person { id } => {
                let person = self.people.iter().find(|person| person.id == *id);
                one_line(person.map_or(id, |person| &person.name), 60)
            }
            Actor::Host { host } => host.label().into(),
        }
    }

    /// An event done by `actor`, on the ticket `task` when it's about one.
    fn event(&self, name: &str, at: i64, actor: Option<&Actor>, task: Option<&Task>) -> Event {
        Event {
            event: name.into(),
            at,
            by: actor.map(who),
            by_name: actor.map(|actor| self.name(actor)),
            repo: task.and_then(|task| task.repo.clone()),
            project: task.and_then(|task| task.project).map(ProjectId::key),
            ticket: task.map(Task::known_key),
            ticket_keys: task.map_or_default(ticket_keys),
            assignee: task.and_then(|task| {
                task.delegate.as_ref().map(party).or_else(|| task.assignee.party().as_ref().map(party))
            }),
            ..Event::default()
        }
    }

    fn party_name(&self, party: &Party) -> String {
        self.name(&match party {
            Party::Person { .. } if party.is_operator() => Actor::Operator,
            Party::Person { id } => Actor::Person { id: id.clone() },
            Party::Bot { id } => Actor::Bot { id: id.clone() },
        })
    }

    /// `what` happened in `thread`, called `title`, by its agent. Its ticket is the one it works on, not one it
    /// plans.
    pub fn in_thread(&self, thread: &ThreadRef, title: Option<&str>, what: InThread<'_>, at: i64) -> Event {
        let actor = match self.bots.iter().find(|bot| bot.thread == thread.id) {
            Some(bot) => Actor::Bot { id: bot.id.clone() },
            None => Actor::Agent { thread: thread.clone() },
        };
        let task = self.tasks.executed_by(thread);
        let on = task.map_or_default(|task| format!(" on {} ({})", task.known_key(), quoted(&task.title)));
        let title = title.or(task.map(|task| task.title.as_str()));
        let called = title.filter(|_| task.is_none()).map_or_default(|title| format!(" ({})", quoted(title)));
        let thread_called = format!("Thread {}{called}", thread.id);
        // Errors, questions and tool names are the agent's: kept to one quoted line, as titles are.
        let (name, text) = match what {
            InThread::Finished => (THREAD_FINISHED, format!("{thread_called} finished a turn{on}.")),
            InThread::Failed(error) => (THREAD_FAILED, format!("{thread_called} failed{on}: {}.", quoted(error))),
            InThread::Paused => {
                (THREAD_PAUSED, format!("{thread_called} is paused{on}: its agent reached its usage limit."))
            }
            InThread::Question(question) => {
                (THREAD_ASKED, format!("{thread_called} has a question{on}: {}.", quoted(question)))
            }
            InThread::Permission(tool) => {
                (THREAD_ASKED, format!("{thread_called} waits for permission to use {}{on}.", quoted(tool)))
            }
        };
        let event = self.event(name, at, Some(&actor), task);
        Event {
            item: format!("thread:{}", thread.id),
            text,
            author: task.map(|task| who(&task.created_by)),
            title: title.map(str::to_owned),
            repo: event.repo.clone().or_else(|| Some(thread.repo.clone())),
            thread: Some(thread.id.clone()),
            ..event
        }
    }
}

/// `trigger` with the people, bots, projects, tickets and reviews its filters name, as people write them, by the
/// ids events have.
///
/// # Errors
/// Names no one has, or that several have.
pub fn resolve(trigger: Trigger, known: Known<'_>, projects: &[Project]) -> Result<Trigger, String> {
    let Trigger::On { event, mut filters } = trigger else { return Ok(trigger) };
    for (name, value) in &mut filters {
        *value = match name.as_str() {
            name if PEOPLE.contains(&name) => resolve_who(name, value, known)?,
            "project" => resolve_project(value, projects)?,
            "ticket" => known
                .tasks
                .all()
                .find(|task| is_one_of(value, &task.known_key(), &ticket_keys(task)))
                .map(Task::known_key)
                .ok_or_else(|| format!("There's no ticket {value}: give its key, such as AH-3"))?,
            "pull_request" => known
                .tasks
                .reviews()
                .find(|review| is_one_of(value, &review.key(), &review_keys(review)))
                .map(PullRequest::key)
                .ok_or_else(|| format!("There's no pull request {value}: give its key, such as PR-3 or demo#19"))?,
            _ => continue,
        };
    }
    Ok(Trigger::On { event, filters })
}

fn is_one_of(wanted: &str, key: &str, others: &[String]) -> bool {
    key.eq_ignore_ascii_case(wanted) || others.iter().any(|other| other.eq_ignore_ascii_case(wanted))
}

fn resolve_who(filter: &str, value: &str, known: Known<'_>) -> Result<String, String> {
    let lower = value.to_lowercase();
    if matches!(lower.as_str(), "me" | "operator")
        || (filter == "by" && matches!(lower.as_str(), "anyone" | "agent" | "app"))
    {
        return Ok(lower);
    }
    if let Some(id) = value.strip_prefix("bot:") {
        return crate::participants::resolve_bot(known.bots, id)
            .map(|id| format!("bot:{id}"))
            .map_err(|e| e.to_string());
    }
    if let Some(id) = value.strip_prefix("person:") {
        let found = known.people.iter().find(|person| person.goes_by(id));
        return found.map(|person| party(&person.party())).ok_or_else(|| format!("There's no teammate {id}"));
    }
    let name = value.strip_prefix('@').unwrap_or(value);
    let is = |other: &str| other.eq_ignore_ascii_case(name) || other.to_lowercase() == name.to_lowercase();
    let bots = known.bots.iter().filter(|bot| is(&bot.id) || is(&bot.name)).map(|bot| format!("bot:{}", bot.id));
    let people = known.people.iter().filter(|person| {
        is(&person.id)
            || person.aliases.iter().any(|id| is(id))
            || is(&person.name)
            || person.accounts.values().flatten().any(|account| account.login.as_deref().is_some_and(is))
    });
    let found: Vec<String> = bots.chain(people.map(|person| party(&person.party()))).collect();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => {
            let words = if filter == "by" { "me, operator, anyone, agent, app" } else { "me, operator" };
            Err(format!("{filter}:{value}: no bot or teammate is called that. Use {words}, or a name or login"))
        }
        several => Err(format!("{filter}:{value} could be any of {}: give one of those", several.join(", "))),
    }
}

fn resolve_project(value: &str, projects: &[Project]) -> Result<String, String> {
    let named: Vec<&Project> = projects.iter().filter(|project| project.name.eq_ignore_ascii_case(value)).collect();
    match named.as_slice() {
        [one] => Ok(one.id.key()),
        [] => ProjectId::named(value)
            .filter(|id| projects.iter().any(|project| project.id == *id))
            .map(ProjectId::key)
            .ok_or_else(|| format!("There's no project {value}: give its name, or its id such as P-3")),
        several => {
            let ids: Vec<String> = several.iter().map(|project| project.id.to_string()).collect();
            Err(format!("More than one project is called {value}: give its id, one of {}", ids.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ar_data::Hub;
    use ar_store::automation_events::{STATUSES, VERDICTS};
    use ar_store::automations::{describe_trigger, parse_trigger};
    use jiff::tz::TimeZone;

    use super::*;
    use crate::model::Assignee;
    use crate::people::PersonAccount;
    use crate::remote::Host;
    use crate::{Applied, NewTask, Op, Role, TaskAction, TaskId};

    const DEMO: &str = if cfg!(windows) { "C:/work/demo" } else { "/work/demo" };

    struct Bench {
        hub: Hub,
        tasks: Tasks,
        people: Vec<Person>,
        bots: Vec<Bot>,
    }

    impl Bench {
        fn new() -> Self {
            let hub = Hub::in_memory().unwrap();
            crate::participants::store_bot(&hub, "hubie", "Hubie");
            crate::participants::store_bot(&hub, "flagship", "Genie");
            let ivan = Person {
                id: "p-ivan".into(),
                name: "Ivan\nPetrov".into(),
                accounts: [(
                    Host::Github,
                    vec![PersonAccount { login: Some("ivanp".into()), ..PersonAccount::new("1") }],
                )]
                .into(),
                ..Person::operator()
            };
            let bots = hub.read(ar_store::bots::all).unwrap();
            Self { tasks: hub.read(crate::data::load).unwrap(), hub, people: vec![Person::operator(), ivan], bots }
        }

        fn known(&self) -> Known<'_> {
            Known { tasks: &self.tasks, people: &self.people, bots: &self.bots }
        }

        fn apply(&mut self, role: Role, op: Op) -> Applied {
            let actor = crate::data::actor(&role);
            let action = TaskAction::new(role, op);
            self.hub.apply(&actor, &action).unwrap();
            self.tasks = self.hub.read(crate::data::load).unwrap();
            action.take().unwrap().0
        }

        /// A ticket for the operator, made by `role`.
        fn ticket(&mut self, role: Role) -> TaskId {
            let new = NewTask {
                title: "Fix \"it\"\nnow".into(),
                repo: Some(DEMO.into()),
                assignee: Assignee::operator(),
                ..NewTask::default()
            };
            self.apply(role, Op::Create(new)).created.unwrap()
        }
    }

    fn hubie() -> Role {
        Role::Bot { id: "hubie".into() }
    }

    fn on(line: &str) -> Trigger {
        parse_trigger(line, &TimeZone::UTC).unwrap()
    }

    /// Whether bot `me`'s automation waiting for `line` hears of `event`.
    fn hears(line: &str, event: &Event, me: &str) -> bool {
        let Trigger::On { event: wanted, filters } = on(line) else { return false };
        event.matches(&wanted, &filters, me)
    }

    #[test]
    fn what_happens_in_a_thread_is_of_the_maker_of_the_ticket_it_works_on() {
        let mut bench = Bench::new();
        let id = bench.ticket(hubie());
        let thread = ThreadRef { repo: PathBuf::from(DEMO), id: "t1".into() };
        let old = "on thread finished author:me by:anyone";
        let chat = bench.known().in_thread(&thread, Some("Chat"), InThread::Finished, 1);
        assert_eq!(chat.text, "Thread t1 (\"Chat\") finished a turn.");
        assert!(!hears(old, &chat, "hubie") && hears(&format!("on thread finished repo:{DEMO}"), &chat, "hubie"));
        bench.apply(Role::Operator, Op::SetStatus { id, status: Status::InDevelopment, comment: None });
        bench.apply(Role::App, Op::Start { id, thread: thread.clone() });
        let work = bench.known().in_thread(&thread, Some("Chat"), InThread::Finished, 1);
        assert_eq!(work.text, "Thread t1 finished a turn on AH-1 (\"Fix 'it' now\").");
        assert!(hears(old, &work, "hubie") && !hears(old, &work, "flagship"));
        assert!(hears("on thread finished by:agent", &work, "flagship"));
        // The bot's own thread is the bot: it doesn't set itself off.
        let home = ThreadRef { repo: PathBuf::from("/h"), id: "hubie-home".into() };
        let own = bench.known().in_thread(&home, None, InThread::Finished, 1);
        assert!(!hears("on thread finished", &own, "hubie") && hears("on thread finished", &own, "flagship"));

        for (what, line, says) in [
            (
                InThread::Failed("Boom\n\"now\""),
                "on thread failed author:me",
                "Thread t1 failed on AH-1 (\"Fix 'it' now\"): \"Boom 'now'\".",
            ),
            (
                InThread::Paused,
                "on thread paused author:me",
                "Thread t1 is paused on AH-1 (\"Fix 'it' now\"): its agent reached its usage limit.",
            ),
            (
                InThread::Question("Which\ncolor?"),
                "on thread asked author:me",
                "Thread t1 has a question on AH-1 (\"Fix 'it' now\"): \"Which color?\".",
            ),
            (
                InThread::Permission("Bash"),
                "on thread asked author:me",
                "Thread t1 waits for permission to use \"Bash\" on AH-1 (\"Fix 'it' now\").",
            ),
        ] {
            let event = bench.known().in_thread(&thread, Some("Chat"), what, 1);
            assert_eq!(event.text, says);
            assert!(hears(line, &event, "hubie") && !hears(line, &event, "flagship"), "{line}");
            assert!(!hears("on thread finished", &event, "hubie"), "{line}");
            let own = bench.known().in_thread(&home, None, what, 1);
            assert!(!hears(line.trim_end_matches(" author:me"), &own, "hubie"), "{line}");
        }
    }

    #[test]
    fn names_are_kept_as_ids() {
        let mut bench = Bench::new();
        bench.ticket(hubie());
        let project = |id, name: &str| Project {
            id: ProjectId(id),
            name: name.into(),
            description: String::new(),
            lead: None,
            status: crate::ProjectStatus::default(),
            start: None,
            target: None,
            created: 1,
            updated: 1,
            archived: false,
            remote: None,
        };
        let projects = [project(3, "New site"), project(4, "Twin"), project(5, "twin")];
        let kept = |line: &str| {
            resolve(on(line), bench.known(), &projects).map(|trigger| describe_trigger(&trigger, &TimeZone::UTC))
        };
        for (line, id) in [
            ("on ticket status author:Genie", "on ticket status author:bot:flagship"),
            ("on ticket status author:ME", "on ticket status author:me"),
            ("on ticket status by:@ivanp", "on ticket status by:person:p-ivan"),
            ("on ticket status by:person:p-ivan", "on ticket status by:person:p-ivan"),
            ("on ticket status assignee:bot:hubie", "on ticket status assignee:bot:hubie"),
            ("on ticket status project:\"new site\"", "on ticket status project:p3"),
            ("on ticket status project:P-4", "on ticket status project:p4"),
            ("on ticket status project:p3", "on ticket status project:p3"),
            ("on ticket status ticket:ah-1", "on ticket status ticket:AH-1"),
            ("every 5m", "every 5m"),
        ] {
            assert_eq!(kept(line).as_deref(), Ok(id), "{line}");
        }
        for (line, says) in [
            ("on ticket status author:nobody", "Use me, operator, or"),
            ("on ticket status author:anyone", "no bot or teammate"),
            ("on ticket status project:Twin", "P-4, P-5"),
            ("on ticket status project:Gone", "no project Gone"),
            ("on ticket status ticket:AH-9", "no ticket AH-9"),
            ("on pull request reviewed pull_request:PR-9", "no pull request PR-9"),
        ] {
            let err = kept(line).unwrap_err();
            assert!(err.contains(says), "{line}: {err}");
        }
    }

    #[test]
    fn the_filters_take_every_status_and_verdict() {
        assert_eq!(Status::ALL.map(status), STATUSES);
        let verdicts = [
            Verdict::Approved,
            Verdict::ChangesRequested,
            Verdict::Commented,
            Verdict::Merge,
            Verdict::Closed,
            Verdict::Chose("x".into()),
        ];
        assert_eq!(verdicts.each_ref().map(verdict), VERDICTS);
    }
}
