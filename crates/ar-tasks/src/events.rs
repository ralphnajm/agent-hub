//! What happens to tickets, reviews and threads as the events bots' automations wait for
//! (`ar_store::automation_events`), and the names in a trigger's filters as the ids those are matched by.

use ar_store::automation_events::{
    Event, PEOPLE, REVIEW_ANSWERED, REVIEW_WAITING, THREAD_FINISHED, TICKET_STATUS, capitalised, one_line, quoted,
};
use ar_store::automations::Trigger;
use ar_store::bots::Bot;

use crate::history::{Change, Entry};
use crate::model::{ReviewChange, Verdict};
use crate::people::Person;
use crate::projects::{Project, ProjectId};
use crate::remote::Remote;
use crate::review::{CodeReview, ReviewId};
use crate::{Actor, Party, Status, Task, TaskId, Tasks, ThreadRef};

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

fn review_keys(review: &CodeReview) -> Vec<String> {
    vec![review.id.to_string()]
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

    /// The ticket `id` moved, as `entry` of its history says; none for any other change.
    pub fn ticket_status(&self, id: TaskId, entry: &Entry) -> Option<Event> {
        let Change::Status { from, to, .. } = &entry.change else { return None };
        let task = self.tasks.get(id)?;
        let key = task.known_key();
        let by = capitalised(&self.name(&entry.actor));
        Some(Event {
            item: format!("ticket:{id}"),
            text: format!("{by} moved {key} ({}) from {} to {}.", quoted(&task.title), from.label(), to.label()),
            from: Some(status(*from)),
            to: Some(status(*to)),
            author: Some(who(&task.created_by)),
            host: Some(host(task.remote.as_ref())),
            title: Some(task.title.clone()),
            url: task.remote.as_ref().and_then(|remote| remote.url.clone()),
            ..self.event(TICKET_STATUS, entry.at, Some(&entry.actor), Some(task))
        })
    }

    fn review(&self, name: &str, at: i64, actor: Option<&Actor>, review: &CodeReview) -> Event {
        let on = self.event(name, at, actor, review.ticket().and_then(|ticket| self.tasks.get(ticket)));
        Event {
            item: format!("review:{}", review.id),
            repo: review.repo.clone().or_else(|| on.repo.clone()),
            review: Some(review.key()),
            review_keys: review_keys(review),
            author: Some(who(&review.created_by)),
            reviewers: review.reviewers.iter().map(|reviewer| party(&reviewer.party)).collect(),
            host: Some(host(review.remote.as_ref())),
            title: Some(review.title.clone()),
            url: review.remote.as_ref().and_then(|remote| remote.url.clone()),
            ..on
        }
    }

    /// The review `id` was answered by `actor` with `answer`, at `at`.
    pub fn review_answered(&self, id: ReviewId, actor: &Actor, answer: &Verdict, at: i64) -> Option<Event> {
        let review = self.tasks.review(id)?;
        let (by, of) = (capitalised(&self.name(actor)), review_named(review));
        let text = match answer {
            Verdict::Approved => format!("{by} approved {of}."),
            Verdict::ChangesRequested => format!("{by} requested changes on {of}."),
            Verdict::Commented => format!("{by} commented on {of}."),
            Verdict::Merge => format!("{by} asked to merge {of} without a review."),
            Verdict::Closed => format!("{by} closed {of}."),
            Verdict::Chose(choice) => format!("{by} chose {} on {of}.", quoted(choice)),
        };
        let comment = review.request.timeline.iter().rev().find_map(|event| match &event.what {
            ReviewChange::Submitted { comment, .. } => Some(comment.clone()),
            _ => None,
        });
        Some(Event {
            text,
            to: Some(verdict(answer).into()),
            comment: comment.flatten(),
            ..self.review(REVIEW_ANSWERED, at, Some(actor), review)
        })
    }

    /// The review `id` started waiting on the operator.
    pub fn review_waiting(&self, id: ReviewId, at: i64) -> Option<Event> {
        let review = self.tasks.review(id)?;
        Some(Event {
            text: format!("{} is waiting on the user.", review_named(review)),
            waiting_on: Some(party(&Party::operator())),
            ..self.review(REVIEW_WAITING, at, None, review)
        })
    }

    /// The agent of `thread`, called `title`, ended its turn. Its ticket is the one it works on, not one it plans.
    pub fn thread_finished(&self, thread: &ThreadRef, title: Option<&str>, at: i64) -> Event {
        let actor = match self.bots.iter().find(|bot| bot.thread == thread.id) {
            Some(bot) => Actor::Bot { id: bot.id.clone() },
            None => Actor::Agent { thread: thread.clone() },
        };
        let task = self.tasks.executed_by(thread);
        let on = task.map_or_default(|task| format!(" on {} ({})", task.known_key(), quoted(&task.title)));
        let title = title.or(task.map(|task| task.title.as_str()));
        let called = title.filter(|_| task.is_none()).map_or_default(|title| format!(" ({})", quoted(title)));
        let event = self.event(THREAD_FINISHED, at, Some(&actor), task);
        Event {
            item: format!("thread:{}", thread.id),
            text: format!("Thread {}{called} finished a turn{on}.", thread.id),
            author: task.map(|task| who(&task.created_by)),
            title: title.map(str::to_owned),
            repo: event.repo.clone().or_else(|| Some(thread.repo.clone())),
            thread: Some(thread.id.clone()),
            ..event
        }
    }
}

/// A review by its key, with the id the review tools take when that differs.
fn review_named(review: &CodeReview) -> String {
    let (key, id) = (review.key(), review.id.to_string());
    let id = if key == id { String::new() } else { format!("review {id}, ") };
    format!("{key} ({id}{})", quoted(&review.title))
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
            "review" => known
                .tasks
                .reviews()
                .find(|review| is_one_of(value, &review.key(), &review_keys(review)))
                .map(CodeReview::key)
                .ok_or_else(|| format!("There's no review {value}: give its key, such as CR-3 or demo#19"))?,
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
        let found = known.people.iter().find(|person| person.id == id);
        return found.map(|person| party(&person.party())).ok_or_else(|| format!("There's no teammate {id}"));
    }
    let name = value.strip_prefix('@').unwrap_or(value);
    let is = |other: &str| other.eq_ignore_ascii_case(name) || other.to_lowercase() == name.to_lowercase();
    let bots = known.bots.iter().filter(|bot| is(&bot.id) || is(&bot.name)).map(|bot| format!("bot:{}", bot.id));
    let people = known.people.iter().filter(|person| {
        is(&person.id)
            || is(&person.name)
            || person.accounts.values().any(|account| account.login.as_deref().is_some_and(is))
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
    use crate::model::{Assignee, ReviewAnswer};
    use crate::remote::{Account, Host};
    use crate::review::ReviewNews;
    use crate::{Applied, NewReview, NewTask, Op, Role, TaskAction};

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
                accounts: [(Host::Github, Account { id: "1".into(), login: Some("ivanp".into()), url: None })].into(),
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
                repo: Some("/work/demo".into()),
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
    fn a_tickets_move_is_its_makers_whoever_moves_it_and_whoever_its_for() {
        let mut bench = Bench::new();
        let id = bench.ticket(hubie());
        let applied = bench.apply(hubie(), Op::SetStatus { id, status: Status::Done, comment: None });
        let event = applied.entries.iter().find_map(|(id, entry)| bench.known().ticket_status(*id, entry)).unwrap();
        assert_eq!(event.text, "Hubie moved AH-1 (\"Fix 'it' now\") from Backlog to Done.");
        assert_eq!((event.from.as_deref(), event.to.as_deref()), (Some("backlog"), Some("done")));
        assert_eq!((event.author.as_deref(), event.assignee.as_deref()), (Some("bot:hubie"), Some("operator")));
        // What `on task done` became: the maker's, its own move too, and no other bot's.
        let old = "on ticket status to:done author:me by:anyone";
        assert!(hears(old, &event, "hubie") && !hears(old, &event, "flagship"));
        assert!(!hears("on ticket status author:me", &event, "hubie"), "its own doing");
        assert!(hears("on ticket status host:local repo:/work/demo ticket:ah-1", &event, "flagship"));
        // A ticket assigned to it but made by the user never was one of its own.
        let id = bench.ticket(Role::Operator);
        let party = Assignee::Bot { id: "hubie".into() };
        bench.apply(Role::Operator, Op::Assign { id, assignee: Some(party), agent: crate::AgentChange::Keep });
        let applied = bench.apply(Role::Operator, Op::SetStatus { id, status: Status::Done, comment: None });
        let event = applied.entries.iter().find_map(|(id, entry)| bench.known().ticket_status(*id, entry)).unwrap();
        assert!(!hears(old, &event, "hubie") && hears("on ticket status assignee:me", &event, "hubie"));
    }

    #[test]
    fn an_answer_and_a_wait_are_of_their_review() {
        let mut bench = Bench::new();
        let ticket = bench.ticket(hubie());
        let review = NewReview { title: "Look".into(), ticket: Some(ticket), ..NewReview::default() };
        let request = Op::RequestReview { review, texts: std::collections::BTreeMap::new() };
        let id = bench.apply(hubie(), request).review.unwrap();
        let waits = bench.known().review_waiting(id, 5).unwrap();
        assert_eq!(waits.text, "CR-1 (\"Look\") is waiting on the user.");
        assert_eq!(waits.review_id(), Some("CR-1"));
        assert!(hears("on review waiting waiting_on:operator by:anyone", &waits, "flagship"), "whoever asked");

        let answer = ReviewAnswer {
            verdict: Verdict::ChangesRequested,
            comment: Some("Not yet".into()),
            line_comments: Vec::new(),
            replies: Vec::new(),
        };
        let applied = bench.apply(Role::Operator, Op::Answer { id, answer });
        let (id, actor, answer) = applied
            .reviews
            .iter()
            .find_map(|(id, actor, news)| match news {
                ReviewNews::Answered { verdict } => Some((*id, actor.clone(), verdict.clone())),
                _ => None,
            })
            .unwrap();
        let event = bench.known().review_answered(id, &actor, &answer, 7).unwrap();
        assert_eq!(event.text, "The user requested changes on CR-1 (\"Look\").");
        assert_eq!((event.comment.as_deref(), event.ticket.as_deref()), (Some("Not yet"), Some("AH-1")));
        assert_eq!((event.repo.as_deref(), event.reviewers.len()), (Some("/work/demo".as_ref()), 1));
        let old = "on review answered author:me by:anyone";
        assert!(hears(old, &event, "hubie") && !hears(old, &event, "flagship"));
        assert!(hears("on review answered to:changes_requested by:operator review:CR-1", &event, "flagship"));
        // Someone else's name is theirs to choose, and stays on one line.
        let ivan = Actor::Person { id: "p-ivan".into() };
        let event = bench.known().review_answered(id, &ivan, &Verdict::Approved, 7).unwrap();
        assert_eq!(event.text, "Ivan Petrov approved CR-1 (\"Look\").");
    }

    #[test]
    fn a_turns_end_is_of_the_maker_of_the_ticket_the_thread_works_on() {
        let mut bench = Bench::new();
        let id = bench.ticket(hubie());
        let thread = ThreadRef { repo: PathBuf::from("/work/demo"), id: "t1".into() };
        let old = "on thread finished author:me by:anyone";
        let chat = bench.known().thread_finished(&thread, Some("Chat"), 1);
        assert_eq!(chat.text, "Thread t1 (\"Chat\") finished a turn.");
        assert!(!hears(old, &chat, "hubie") && hears("on thread finished repo:/work/demo", &chat, "hubie"));
        bench.apply(Role::Operator, Op::SetStatus { id, status: Status::InDevelopment, comment: None });
        bench.apply(Role::App, Op::Start { id, thread: thread.clone() });
        let work = bench.known().thread_finished(&thread, Some("Chat"), 1);
        assert_eq!(work.text, "Thread t1 finished a turn on AH-1 (\"Fix 'it' now\").");
        assert!(hears(old, &work, "hubie") && !hears(old, &work, "flagship"));
        assert!(hears("on thread finished by:agent", &work, "flagship"));
        // The bot's own thread is the bot: it doesn't set itself off.
        let home = ThreadRef { repo: PathBuf::from("/h"), id: "hubie-home".into() };
        let own = bench.known().thread_finished(&home, None, 1);
        assert!(!hears("on thread finished", &own, "hubie") && hears("on thread finished", &own, "flagship"));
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
            ("on review answered review:CR-9", "no review CR-9"),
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
