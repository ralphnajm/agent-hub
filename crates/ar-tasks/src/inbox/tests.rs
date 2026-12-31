use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ar_data::Effect;
use ar_data::sync::{Connector, ConnectorStatus, Context, Engine, Outcome, Schedule, SyncError};
use ar_store::automation_events::capitalised;

use super::*;
use crate::connection::{ConnectionAction, HostedRepo, PullRequests};
use crate::hosted::pull_requests::{PulledPullRequest, PulledPullRequestComment, PulledPullRequests, PulledRound};
use crate::hosted::{Pulled, PulledComment, PulledPerson, PulledTicket};
use crate::model::{Assignee, MergeCommit, ReviewAnswer};
use crate::pull_request::PullRequestChecks;
use crate::{
    Account, AgentChange, AgentSpec, Host, HostedAction, NewPullRequest, NewTask, Op, Party, RemoteId, Role,
    TaskAction, ThreadRef, mentions,
};

/// A hub with the bot Hubie, Linear's team WW and GitHub's repo o/demo, both as Ada: the operator.
struct Bench {
    hub: Arc<Hub>,
    now: i64,
}

fn hubie() -> Role {
    Role::Bot { id: "hubie".into() }
}

fn connector(host: Host) -> DataActor {
    DataActor::Connector { name: host.key().into() }
}

fn you(text: &str) -> String {
    text.replace("@you", &mentions::link(&Party::operator(), "You"))
}

fn person(id: &str) -> PulledPerson {
    PulledPerson {
        id: id.into(),
        name: capitalised(id),
        login: Some(id.into()),
        email: None,
        avatar: None,
        url: None,
        active: true,
        app: false,
        github: None,
    }
}

fn answer(verdict: Verdict, comment: &str) -> ReviewAnswer {
    let comment = Some(comment.to_owned()).filter(|comment| !comment.is_empty());
    ReviewAnswer { verdict, comment, line_comments: Vec::new(), replies: Vec::new() }
}

fn comment_on(id: PullRequestId, path: Option<&str>, text: &str) -> Op {
    Op::ReviewComment {
        id,
        thread: None,
        text: Some(text.into()),
        resolve: None,
        path: path.map(str::to_owned),
        lines: None,
        code: None,
    }
}

/// A GitHub that takes whatever is sent to it.
struct TakesAll;

impl Connector for TakesAll {
    fn name(&self) -> &'static str {
        Host::Github.key()
    }

    fn schedule(&self) -> Schedule {
        Schedule::default()
    }

    fn pull(&self, _: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        Ok(Vec::new())
    }

    fn push(&self, _: &Effect, _: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Done)
    }

    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }
}

const NONE: [&str; 0] = [];
const DAY: i64 = 24 * 3600;

impl Bench {
    /// The hub before anyone looks at what changes.
    fn unobserved() -> Self {
        let hub = Arc::new(Hub::in_memory().unwrap());
        crate::participants::store_bot(&hub, "hubie", "Hubie");
        hub.apply(&DataActor::App, &ConnectionAction::TokenSaved { host: Host::Linear }).unwrap();
        let team = ConnectionAction::SetTeam { host: Host::Linear, team: "ww".into(), on: true };
        hub.apply(&DataActor::Operator, &team).unwrap();
        let verified = ConnectionAction::Verified {
            host: Host::Github,
            viewer: Account { id: "ada".into(), login: Some("ada".into()), url: None },
            teams: Vec::new(),
            repos: vec![HostedRepo { name: "o/demo".into(), path: "/demo".into(), reachable: true, push: None }],
            from_cli: false,
        };
        hub.apply(&connector(Host::Github), &verified).unwrap();
        Self { now: hub.now(), hub }
    }

    fn new() -> Self {
        let bench = Self::unobserved();
        observe(&bench.hub);
        bench
    }

    fn apply(&self, role: Role, op: Op) -> crate::Applied {
        let actor = crate::data::actor(&role);
        let action = TaskAction::new(role, op);
        self.hub.apply(&actor, &action).unwrap();
        action.take().unwrap().0
    }

    fn act(&self, action: &InboxAction) {
        self.hub.apply(&DataActor::Operator, action).unwrap();
    }

    fn ticket(&self, role: Role, assignee: Assignee) -> TaskId {
        let new =
            NewTask { title: "Work".into(), repo: Some("/work".into()), assignee, ready: true, ..NewTask::default() };
        self.apply(role, Op::Create(new)).created.unwrap()
    }

    /// A ticket of Hubie's that the operator watches, as they made it.
    fn watched(&self) -> TaskId {
        self.ticket(Role::Operator, Assignee::Bot { id: "hubie".into() })
    }

    fn comment(&self, role: Role, id: TaskId, text: &str) {
        self.apply(role, Op::Comment { id, text: you(text) });
    }

    fn status(&self, role: Role, id: TaskId, status: Status, comment: Option<&str>) {
        self.apply(role, Op::SetStatus { id, status, comment: comment.map(you) });
    }

    fn ask(&self, role: Role, ticket: TaskId, summary: &str) -> PullRequestId {
        let mut review = NewPullRequest { title: "Look".into(), ticket: Some(ticket), ..NewPullRequest::default() };
        review.request.summary = summary.into();
        self.apply(role, Op::RequestReview { review, texts: BTreeMap::new() }).review.unwrap()
    }

    /// Has GitHub take what waits to be sent there.
    fn send_all(&self) {
        let engine = Engine::start(&self.hub, vec![Box::new(TakesAll)]).unwrap();
        let started = Instant::now();
        while !self.hub.read(|read| read.unsent(Host::Github.key())).unwrap().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(10), "it isn't sent");
            std::thread::sleep(Duration::from_millis(10));
        }
        engine.shutdown();
    }

    fn inbox(&self) -> Inbox {
        self.hub.read(load).unwrap()
    }

    fn subjects(&self) -> Vec<Subject> {
        self.inbox().entries.into_iter().map(|entry| entry.subject).collect()
    }

    fn entry(&self, subject: &Subject) -> InboxEntry {
        self.hub.read(|read| read.get::<InboxEntry>(&subject.to_string())).unwrap().unwrap()
    }

    /// The unread entries as `<subject> <what> by <who> > <excerpt>`, by subject; they're read then.
    fn news(&self) -> Vec<String> {
        let mut unread = self.inbox().entries;
        unread.retain(|entry| entry.unread);
        unread.sort_by(|a, b| a.subject.cmp(&b.subject));
        self.act(&InboxAction::ReadAll(self.subjects()));
        let line = |entry: InboxEntry| {
            let what = match &entry.what {
                What::Moved { to } => format!("moved to {}", to.label()),
                What::Reviewed { verdict } => format!("reviewed: {}", verdict.label()),
                other => format!("{other:?}"),
            };
            let by = match entry.by {
                Some(Actor::Bot { id } | Actor::Person { id }) => id,
                Some(Actor::Agent { .. }) => "agent".into(),
                Some(Actor::Host { host }) => host.label().into(),
                other => format!("{other:?}"),
            };
            let said = Some(entry.excerpt).filter(|said| !said.is_empty());
            format!("{} {what} by {by}{}", entry.subject, said.map_or_default(|said| format!(" > {said}")))
        };
        unread.into_iter().map(line).collect()
    }

    /// Linear's WW-1, by Grace, as a pull sees it now.
    fn issue(&self) -> PulledTicket {
        PulledTicket {
            id: "i-1".into(),
            key: "WW-1".into(),
            url: None,
            team: "ww".into(),
            title: "Sync".into(),
            description: "Why".into(),
            state: None,
            assignee: None,
            creator: Some("grace".into()),
            subscribers: Vec::new(),
            priority: 3,
            parent: None,
            blocked_by: Vec::new(),
            previous_keys: Vec::new(),
            project: None,
            milestone: None,
            estimate: None,
            labels: Vec::new(),
            created: self.now - 600,
            updated: self.now - 300,
            archived: false,
        }
    }

    fn said(&self, id: &str, by: &str, ago: i64, body: &str) -> PulledComment {
        PulledComment {
            parent: None,
            id: id.into(),
            issue: "i-1".into(),
            url: None,
            author: Some(by.into()),
            body: body.into(),
            created: self.now - ago,
        }
    }

    fn page(issue: &PulledTicket, comments: Vec<PulledComment>) -> Pulled {
        let mut page = Pulled::new(Host::Linear);
        page.viewer = Some(person("ada"));
        page.people = vec![person("grace")];
        page.tickets = vec![issue.clone()];
        page.comments = comments;
        page
    }

    fn store(&self, page: Pulled) {
        self.hub.apply(&connector(Host::Linear), &HostedAction::store(page)).unwrap();
    }

    fn pull(&self, issue: &PulledTicket, comments: Vec<PulledComment>) {
        self.store(Self::page(issue, comments));
    }

    /// Ivan's pull request 19, asking Ada, as a pull sees it now.
    fn pr(&self) -> PulledPullRequest {
        PulledPullRequest {
            id: "node19".into(),
            number: 19,
            url: "https://github.com/o/demo/pull/19".into(),
            title: "A change".into(),
            body: String::new(),
            author: Some("ivan".into()),
            reviewers: vec!["ada".into()],
            branch: "work19".into(),
            head: "head".into(),
            head_repo: None,
            base_branch: "main".into(),
            base: "base".into(),
            created: self.now - 600,
            updated: self.now - 300,
            open: true,
            draft: false,
            changes_requested: false,
            approved: false,
            reviewer_answers: BTreeMap::new(),
            involves_viewer: true,
            checks: PullRequestChecks::None,
            check_runs: Vec::new(),
            checks_unreported: false,
            checks_truncated: false,
            merged: None,
            rounds: Vec::new(),
            threads: Vec::new(),
            comments: Vec::new(),
        }
    }

    fn pull_pr_as(&self, backfill: bool, review: &PulledPullRequest) {
        let page = PulledPullRequests {
            repo: "/demo".into(),
            scope: "o/demo".into(),
            selection: PullRequests::InvolvingMe,
            viewer: person("ada"),
            people: vec![person("ivan"), person("grace")],
            reviews: vec![review.clone()],
            missing: Vec::new(),
            backfill,
            // After the answers its tests have there, which it has read.
            asked_at: self.now + 120,
        };
        self.hub.apply(&connector(Host::Github), &HostedAction::StoreReviews(Box::new(page))).unwrap();
    }

    fn pull_pr(&self, review: &PulledPullRequest) {
        self.pull_pr_as(false, review);
    }

    fn pr_said(&self, id: &str, by: &str, ago: i64, body: &str) -> PulledPullRequestComment {
        PulledPullRequestComment {
            remote: RemoteId { id: Some(id.into()), url: None },
            by: Some(by.into()),
            at: self.now - ago,
            body: body.into(),
            edited: None,
            round: None,
        }
    }

    fn round(&self, id: &str, by: &str, ago: i64, verdict: Verdict, body: &str) -> PulledRound {
        let remote = RemoteId { id: Some(id.into()), url: None };
        PulledRound { remote, by: Some(by.into()), at: self.now - ago, verdict, body: body.into(), edited: None }
    }
}

#[test]
fn a_ticket_that_needs_the_operator_is_an_entry_of_what_it_needs() {
    let bench = Bench::new();
    let id = bench.ticket(hubie(), Assignee::operator());
    assert_eq!(bench.news(), ["ticket:t1 Assigned by hubie"]);
    bench.comment(hubie(), id, "Which\nkey, @you?");
    assert_eq!(bench.news(), ["ticket:t1 Mentioned by hubie > Which key, @You?"]);
    bench.status(hubie(), id, Status::Blocked, Some("@you which sender?"));
    assert_eq!(bench.news(), ["ticket:t1 Question by hubie > @You which sender?"]);
    let rows = bench.hub.read(|read| crate::data::history_rows(read, id)).unwrap();
    let n = rows.iter().rfind(|row| matches!(row.entry.change, crate::history::Change::Comment { .. })).unwrap().n;
    assert_eq!(bench.entry(&Subject::Ticket(id)).place, Some(Place::Comment(n)));
    // Asked again before they answered is news too.
    bench.comment(hubie(), id, "@you still open");
    assert_eq!(bench.news(), ["ticket:t1 Question by hubie > @You still open"]);

    // Finished work an agent did for them, with no pull request.
    let work = bench.ticket(Role::Operator, Assignee::operator());
    let agent = AgentSpec { kind: ar_agents::AgentKind::Hub, model: None, effort: None };
    bench.apply(Role::Operator, Op::Assign { id: work, assignee: None, agent: AgentChange::Set(Some(agent)) });
    let thread = ThreadRef { repo: "/work".into(), id: "worker".into() };
    bench.apply(Role::App, Op::Start { id: work, thread: thread.clone() });
    assert_eq!(bench.news(), NONE, "its agent at work");
    bench.apply(Role::Agent { thread }, Op::Complete { id: work, outcome: "Built it".into() });
    assert_eq!(bench.news(), ["ticket:t2 ToReview by agent > Built it"]);

    // Their ticket, blocked on the bot, which answers.
    let asks = bench.ticket(Role::Operator, Assignee::operator());
    let ask = format!("{} which?", mentions::link(&Party::Bot { id: "hubie".into() }, "Hubie"));
    bench.status(Role::Operator, asks, Status::Blocked, Some(&ask));
    bench.comment(hubie(), asks, "The first");
    assert_eq!(bench.news(), ["ticket:t3 Answered by hubie > The first"]);
}

#[test]
fn a_ticket_that_was_theirs_already_isnt_assigned_again_by_a_move() {
    let bench = Bench::new();
    let id = bench.ticket(Role::Operator, Assignee::operator());
    bench.status(hubie(), id, Status::InDevelopment, None);
    bench.status(hubie(), id, Status::ToDo, None);
    assert_eq!(bench.news(), NONE);
    let party = Assignee::Bot { id: "hubie".into() };
    bench.apply(Role::Operator, Op::Assign { id, assignee: Some(party), agent: AgentChange::Keep });
    bench.apply(hubie(), Op::Assign { id, assignee: Some(Assignee::operator()), agent: AgentChange::Keep });
    assert_eq!(bench.news(), ["ticket:t1 Assigned by hubie"]);
}

#[test]
fn each_version_of_a_plan_waits_on_them_once() {
    let bench = Bench::new();
    let id = bench.ticket(Role::Operator, Assignee::operator());
    let subject = Subject::Ticket(id);
    bench.status(Role::Operator, id, Status::Planning, None);
    let planner = ThreadRef { repo: "/work".into(), id: "planner".into() };
    bench.apply(Role::App, Op::StartPlanning { id, thread: planner.clone() });
    let write = |text: &str| {
        bench.apply(Role::Agent { thread: planner.clone() }, Op::WritePlan { id, text: text.into(), note: None });
    };
    write("One");
    assert_eq!(bench.entry(&subject).place, Some(Place::Plan(1)));
    assert_eq!(bench.news(), ["ticket:t1 PlanReady by agent"]);
    let sent_back = Op::DecidePlan { id, version: None, approve: false, note: Some("Smaller".into()) };
    bench.apply(Role::Operator, sent_back);
    assert_eq!(bench.news(), NONE);
    write("Two");
    assert_eq!(bench.entry(&subject).place, Some(Place::Plan(2)));
    assert_eq!(bench.news(), ["ticket:t1 PlanReady by agent"]);
    // A bot's ticket has its plan approved by the bot, also when they watch it.
    let other = bench.watched();
    bench.status(hubie(), other, Status::Planning, None);
    let thread = ThreadRef { repo: "/work".into(), id: "other-planner".into() };
    bench.apply(Role::App, Op::StartPlanning { id: other, thread: thread.clone() });
    let plan = Op::WritePlan { id: other, text: "X".into(), note: Some("Smaller than it looked".into()) };
    bench.apply(Role::Agent { thread }, plan);
    let task = bench.hub.read(|read| read.get::<Task>(&other.key())).unwrap().unwrap();
    assert_eq!(task.status, Status::Blocked);
    assert_eq!(bench.news(), NONE);
}

#[test]
fn a_ticket_they_watch_says_how_it_moved_and_what_was_said() {
    let bench = Bench::new();
    let id = bench.watched();
    bench.status(hubie(), id, Status::InDevelopment, None);
    assert_eq!(bench.news(), NONE);
    bench.comment(hubie(), id, "Halfway");
    assert_eq!(bench.news(), ["ticket:t1 Commented by hubie > Halfway"]);
    let ask = format!("{} go on?", mentions::link(&Party::Bot { id: "genie".into() }, "Genie"));
    bench.status(hubie(), id, Status::Blocked, Some(&ask));
    assert_eq!(bench.news(), NONE, "it asks another bot");
    bench.comment(hubie(), id, "Still waiting");
    assert_eq!(bench.news(), ["ticket:t1 Commented by hubie > Still waiting"]);
    bench.status(hubie(), id, Status::ToDo, None);
    bench.status(hubie(), id, Status::Blocked, Some("@you go on?"));
    assert_eq!(bench.news(), ["ticket:t1 Question by hubie > @You go on?"]);
    bench.status(hubie(), id, Status::InReview, None);
    assert_eq!(bench.news(), ["ticket:t1 moved to In review by hubie"]);
    bench.apply(hubie(), Op::Complete { id, outcome: "In main".into() });
    assert_eq!(bench.news(), ["ticket:t1 moved to Done by hubie > In main"]);
    // One they don't watch says nothing, unless it mentions them.
    let other = bench.ticket(hubie(), Assignee::Bot { id: "hubie".into() });
    bench.comment(hubie(), other, "Mine");
    bench.status(hubie(), other, Status::Cancelled, None);
    assert_eq!(bench.news(), NONE);
    bench.comment(hubie(), other, "@you see this");
    assert_eq!(bench.news(), ["ticket:t2 Mentioned by hubie > @You see this"]);
}

#[test]
fn news_about_a_subject_takes_its_one_entry_over() {
    let bench = Bench::new();
    let id = bench.watched();
    let subject = Subject::Ticket(id);
    bench.comment(hubie(), id, "One");
    bench.comment(hubie(), id, "Two");
    let entry = bench.entry(&subject);
    assert_eq!((bench.inbox().entries.len(), bench.inbox().unread), (1, 1));
    assert_eq!((entry.excerpt.as_str(), entry.n), ("Two", 2));
    bench.act(&InboxAction::Read(subject.clone()));
    assert_eq!((bench.inbox().entries.len(), bench.inbox().unread), (1, 0));
    bench.act(&InboxAction::Unread(subject.clone()));
    assert_eq!((bench.inbox().unread, bench.entry(&subject).n), (1, 2), "nothing new");

    // Deleting takes it out, and back with Undo; its ticket stays as it was.
    bench.act(&InboxAction::Delete(subject.clone()));
    assert_eq!(bench.inbox(), Inbox::default());
    assert!(bench.hub.read(|read| read.get::<Task>(&id.key())).unwrap().unwrap().is_open());
    bench.act(&InboxAction::Restore(subject.clone()));
    assert_eq!((bench.inbox().unread, bench.entry(&subject).n), (1, 2));
    // News brings a deleted one back, and still counts up.
    bench.act(&InboxAction::Delete(subject.clone()));
    bench.comment(hubie(), id, "Three");
    assert_eq!((bench.inbox().unread, bench.entry(&subject).n), (1, 3));

    // Delete all read leaves the unread.
    bench.act(&InboxAction::ReadAll(bench.subjects()));
    let other = bench.watched();
    bench.comment(hubie(), other, "New");
    bench.act(&InboxAction::DeleteRead(bench.subjects()));
    let left: Vec<Subject> = bench.inbox().entries.into_iter().map(|entry| entry.subject).collect();
    assert_eq!(left, [Subject::Ticket(other)]);
}

#[test]
fn what_the_operator_does_makes_no_entry_and_reads_the_one_there_is() {
    let bench = Bench::new();
    let id = bench.watched();
    bench.comment(Role::Operator, id, "Go");
    bench.status(Role::Operator, id, Status::InDevelopment, None);
    assert_eq!(bench.inbox(), Inbox::default());
    bench.status(hubie(), id, Status::Blocked, Some("@you which?"));
    assert_eq!(bench.inbox().unread, 1);
    bench.comment(Role::Operator, id, "The first");
    assert_eq!((bench.inbox().entries.len(), bench.inbox().unread), (1, 0));
    // Marking its thread done is their doing, though the app writes it.
    bench.comment(hubie(), id, "Done soon");
    bench.status(Role::App, id, Status::Done, None);
    assert_eq!(bench.news(), NONE);

    let work = bench.ticket(Role::Operator, Assignee::operator());
    let review = bench.ask(hubie(), work, "");
    assert_eq!(bench.inbox().unread, 1);
    bench.apply(Role::Operator, Op::Answer { id: review, answer: answer(Verdict::ChangesRequested, "Not yet") });
    assert_eq!(bench.news(), NONE);
}

#[test]
fn a_refused_action_leaves_nothing_and_only_the_operator_changes_the_inbox() {
    let bench = Bench::new();
    let id = bench.watched();
    let empty = TaskAction::new(hubie(), Op::Comment { id, text: " ".into() });
    bench.hub.apply(&crate::data::actor(&hubie()), &empty).unwrap_err();
    assert_eq!(bench.inbox(), Inbox::default());
    bench.comment(hubie(), id, "Hi");
    let subject = Subject::Ticket(id);
    let bot = crate::data::actor(&hubie());
    for action in [InboxAction::ReadAll(vec![subject.clone()]), InboxAction::Delete(subject.clone())] {
        bench.hub.apply(&bot, &action).unwrap_err();
    }
    assert_eq!(bench.inbox().unread, 1);
    let applied = bench.hub.apply(&DataActor::Operator, &InboxAction::Read(subject.clone())).unwrap();
    assert_eq!(applied.changes.kinds().into_iter().collect::<Vec<_>>(), KINDS, "only entries are written");
    assert!(applied.effects.is_empty(), "and nothing goes to a host");
    let gone = InboxAction::Read(Subject::Ticket(TaskId(9)));
    bench.hub.apply(&DataActor::Operator, &gone).unwrap_err();

    // What the app says happened is told once for its place.
    let news = |n| News {
        subject: subject.clone(),
        what: What::Question,
        by: None,
        excerpt: "Which?".into(),
        place: Some(Place::Comment(n)),
        at: bench.now,
        private: false,
    };
    bench.hub.apply(&bot, &InboxAction::Happened(news(7))).unwrap_err();
    for (n, count) in [(7, 2), (7, 2), (8, 3)] {
        bench.hub.apply(&DataActor::App, &InboxAction::Happened(news(n))).unwrap();
        assert_eq!(bench.entry(&subject).n, count);
    }
}

#[test]
fn a_pull_request_is_the_entry_of_its_request_and_its_ticket_of_the_merge() {
    let bench = Bench::new();
    let work = bench.ticket(Role::Operator, Assignee::operator());
    bench.status(Role::Operator, work, Status::InDevelopment, None);
    let id = bench.ask(hubie(), work, "");
    let ticket = bench.hub.read(|read| read.get::<Task>(&work.key())).unwrap().unwrap();
    assert_eq!(ticket.status, Status::InReview);
    assert_eq!(bench.news(), ["pull_request:r1 ReviewRequested by hubie"], "and none for the ticket");

    bench.apply(hubie(), comment_on(id, None, "Look at a.rs first"));
    let CommentRef::Overview { .. } = said_at(&bench, id) else { panic!("it's on the conversation") };
    assert_eq!(bench.news(), ["pull_request:r1 Commented by hubie > Look at a.rs first"]);
    bench.apply(hubie(), comment_on(id, Some("src/a.rs"), "Here"));
    assert_eq!(said_at(&bench, id), CommentRef::Thread { thread: 1, index: 0 });
    assert_eq!(bench.news(), ["pull_request:r1 Commented by hubie > Here"]);

    // Asked again after changes, with what its author says of them.
    bench.apply(Role::Operator, Op::Answer { id, answer: answer(Verdict::ChangesRequested, "Rename it") });
    bench.ask(hubie(), work, "Renamed");
    assert_eq!(bench.news(), ["pull_request:r1 ReviewRequested by hubie > Renamed"]);
    bench.apply(Role::App, Op::ReviewMerged { id, commit: "abc1234".into(), subject: "Work".into() });
    assert_eq!(bench.news(), ["ticket:t1 moved to Done by Some(App)"]);

    // On a bot's ticket it's the bot's to review: they watch the ticket, and it's what says so.
    let theirs = bench.watched();
    bench.status(Role::Operator, theirs, Status::InDevelopment, None);
    let id = bench.ask(Role::App, theirs, "");
    assert_eq!(bench.news(), ["ticket:t2 moved to In review by Some(App)"]);
    let note = Some("Please look too".to_owned());
    bench.apply(hubie(), Op::AddReviewer { id, party: Party::operator(), note });
    assert_eq!(bench.news(), ["pull_request:r2 ReviewRequested by hubie > Please look too"]);
    bench.apply(hubie(), Op::Answer { id, answer: answer(Verdict::Approved, "Fine") });
    // With no branch to merge, that ends the work too.
    let told = ["ticket:t2 moved to Done by hubie", "pull_request:r2 reviewed: approved by hubie > Fine"];
    assert_eq!(bench.news(), told);
}

fn said_at(bench: &Bench, id: PullRequestId) -> CommentRef {
    match bench.entry(&Subject::PullRequest(id)).place {
        Some(Place::Said(at)) => at,
        other => panic!("{other:?}"),
    }
}

#[test]
fn linear_brings_an_assignment_a_mention_and_comments_they_watch() {
    let bench = Bench::new();
    let mut issue = bench.issue();
    bench.pull(&issue, vec![bench.said("c1", "grace", 200, "Not for you")]);
    assert_eq!(bench.news(), NONE);
    issue.assignee = Some("ada".into());
    issue.updated += 1;
    bench.pull(&issue, Vec::new());
    assert_eq!(bench.news(), ["ticket:h1 Assigned by Linear"]);
    let comments = vec![bench.said("c2", "grace", 90, "Can @ada look?"), bench.said("c3", "grace", 80, "@adam too")];
    bench.pull(&issue, comments.clone());
    assert_eq!(bench.news(), ["ticket:h1 Mentioned by grace > Can @ada look?"]);
    // The same page again, or a comment that was edited, is no news.
    bench.pull(&issue, comments);
    bench.pull(&issue, vec![bench.said("c2", "grace", 90, "Can @ada look now?")]);
    assert_eq!(bench.news(), NONE);

    issue.subscribers = vec!["ada".into()];
    issue.updated += 1;
    bench.pull(&issue, vec![bench.said("c4", "grace", 50, "Ready")]);
    assert_eq!(bench.news(), ["ticket:h1 Commented by grace > Ready"]);
    // One said there before their own word is one they saw; their word reads the entry.
    bench.pull(&issue, vec![bench.said("c5", "grace", -1, "Really")]);
    assert_eq!(bench.inbox().unread, 1);
    bench.pull(&issue, vec![bench.said("c6", "grace", -2, "Hm?"), bench.said("c7", "ada", -60, "Yes")]);
    assert_eq!(bench.news(), NONE);
}

#[test]
fn what_was_said_while_the_app_was_closed_is_news_for_a_week() {
    let bench = Bench::new();
    let issue = bench.issue();
    bench.pull(&issue, vec![bench.said("c1", "grace", 8 * DAY, "@ada last week")]);
    assert_eq!(bench.news(), NONE);
    bench.pull(&issue, vec![bench.said("c2", "grace", 3 * DAY, "@ada on Friday")]);
    assert_eq!(bench.news(), ["ticket:h1 Mentioned by grace > @ada on Friday"]);

    let mut pr = bench.pr();
    bench.pull_pr(&pr);
    bench.news();
    for (id, ago, told) in [("p1", 8 * DAY, false), ("p2", 3 * DAY, true)] {
        pr.updated += 1;
        pr.comments.push(bench.pr_said(id, "ivan", ago, "Ready?"));
        bench.pull_pr(&pr);
        let expected: &[&str] = if told { &["pull_request:q1 Commented by ivan > Ready?"] } else { &[] };
        assert_eq!(bench.news(), expected, "{ago}");
    }
}

/// One that's first seen after its repo's first listing, with a conversation from before.
#[test]
fn a_pull_request_that_comes_into_scope_later_is_one_entry_of_the_last_thing_said() {
    let first_seen = |change: &dyn Fn(&Bench, &mut PulledPullRequest)| {
        let bench = Bench::new();
        let mut pr = PulledPullRequest { created: bench.now - 20 * DAY, ..bench.pr() };
        pr.comments = [("c1", 8), ("c2", 5), ("c3", 3)]
            .map(|(id, days)| bench.pr_said(id, "ivan", days * DAY, &format!("{days} days ago")))
            .into();
        change(&bench, &mut pr);
        bench.pull_pr(&pr);
        if let Some(entry) = bench.inbox().entries.first() {
            assert_eq!(entry.n, 1, "told once");
        }
        bench.news()
    };
    // Waiting on them, that's what it says, whatever was said.
    assert_eq!(first_seen(&|_, _| {}), ["pull_request:q1 ReviewRequested by ivan"]);
    // Opened by them, or reviewed by them before what was said: the last of the week.
    let opened = |_: &Bench, pr: &mut PulledPullRequest| {
        pr.author = Some("ada".into());
        pr.reviewers.clear();
        pr.comments[2].by = Some("grace".into());
    };
    assert_eq!(first_seen(&opened), ["pull_request:q1 Commented by grace > 3 days ago"]);
    let reviewed = |days: i64| {
        move |bench: &Bench, pr: &mut PulledPullRequest| {
            pr.reviewers.clear();
            pr.reviewer_answers.insert("ada".into(), Verdict::Approved);
            pr.rounds = vec![bench.round("r1", "ada", days * DAY, Verdict::Approved, "Good")];
        }
    };
    assert_eq!(first_seen(&reviewed(9)), ["pull_request:q1 Commented by ivan > 3 days ago"]);
    assert_eq!(first_seen(&reviewed(2)), NONE, "they had the last word");
    // Nothing said this week.
    let quiet = |bench: &Bench, pr: &mut PulledPullRequest| {
        opened(bench, pr);
        pr.comments.truncate(1);
    };
    assert_eq!(first_seen(&quiet), NONE);
}

#[test]
fn linears_own_moves_and_imports_make_none() {
    let bench = Bench::new();
    let state = |id: &str, kind: &str| crate::connection::WorkflowState {
        id: id.into(),
        name: id.into(),
        kind: kind.into(),
        color: None,
    };
    let mut issue = bench.issue();
    issue.subscribers = vec!["ada".into()];
    issue.assignee = Some("ada".into());
    issue.state = Some(state("todo", "unstarted"));
    let comments = vec![bench.said("c1", "grace", 60, "Hello @ada")];
    bench.store(Bench::page(&issue, comments).imported());
    assert_eq!(bench.inbox(), Inbox::default(), "the first import");
    issue.state = Some(state("done", "completed"));
    issue.updated += 1;
    bench.pull(&issue, Vec::new());
    let task = bench.hub.read(|read| crate::hosted::task_by_remote(read, Host::Linear, "i-1")).unwrap().unwrap();
    assert_eq!((task.status, bench.inbox().entries.len()), (Status::Done, 0));
    // One made and taken by themselves there.
    let mine = PulledTicket {
        id: "i-2".into(),
        key: "WW-2".into(),
        creator: Some("ada".into()),
        assignee: Some("ada".into()),
        ..bench.issue()
    };
    bench.pull(&mine, Vec::new());
    assert_eq!(bench.inbox(), Inbox::default());
    // What a bot does here on a Linear ticket is news as on any other.
    bench.apply(hubie(), Op::Comment { id: task.id, text: "Shipped".into() });
    assert_eq!(bench.news(), ["ticket:h1 Commented by hubie > Shipped"]);
}

#[test]
fn github_brings_requests_answers_and_comments_once() {
    let bench = Bench::new();
    let mut pr = bench.pr();
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), ["pull_request:q1 ReviewRequested by ivan"]);
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), NONE, "the same again");
    pr.updated += 1;
    pr.comments = vec![bench.pr_said("c0", "ivan", 8 * DAY, "Old"), bench.pr_said("c1", "ivan", 90, "Ready?")];
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), ["pull_request:q1 Commented by ivan > Ready?"]);
    pr.updated += 1;
    pr.rounds = vec![bench.round("r1", "grace", 80, Verdict::ChangesRequested, "Close")];
    pr.changes_requested = true;
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), ["pull_request:q1 reviewed: changes requested by grace > Close"]);
    // Their own answer over there reads the entry, and what was said before it.
    pr.updated += 1;
    pr.comments.push(bench.pr_said("c2", "ivan", -1, "Fixed"));
    bench.pull_pr(&pr);
    assert_eq!(bench.inbox().unread, 1);
    pr.updated += 1;
    pr.changes_requested = false;
    pr.reviewers.clear();
    pr.reviewer_answers.insert("ada".into(), Verdict::Approved);
    pr.comments.push(bench.pr_said("c3", "ivan", -2, "All of it"));
    pr.rounds.push(bench.round("r2", "ada", -60, Verdict::Approved, "Good"));
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), NONE);
    // Asked again.
    pr.updated += 1;
    pr.reviewers = vec!["ada".into()];
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), ["pull_request:q1 ReviewRequested by GitHub"]);
    // Merged, with no ticket: nothing asks anything of them.
    pr.open = false;
    pr.merged = Some(MergeCommit { commit: "abc".into(), subject: "A change".into(), at: bench.now });
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), NONE);
}

#[test]
fn a_pull_request_that_only_involves_them_or_is_imported_makes_none() {
    let bench = Bench::new();
    let mut pr = bench.pr();
    pr.comments = vec![bench.pr_said("c1", "ivan", 90, "Ready?")];
    bench.pull_pr_as(true, &pr);
    assert_eq!(bench.inbox(), Inbox::default(), "a repo's first import");

    let mut other = PulledPullRequest { id: "node20".into(), number: 20, branch: "b20".into(), ..bench.pr() };
    other.reviewers = vec!["grace".into()];
    other.comments = vec![bench.pr_said("c2", "ivan", 90, "Grace?")];
    bench.pull_pr(&other);
    assert_eq!(bench.inbox(), Inbox::default(), "neither opened nor reviewed by them");

    // One they opened: others' answers, and not that they opened it.
    let mut mine = PulledPullRequest { id: "node21".into(), number: 21, branch: "b21".into(), ..bench.pr() };
    mine.author = Some("ada".into());
    mine.reviewers = vec!["grace".into()];
    bench.pull_pr(&mine);
    assert_eq!(bench.inbox(), Inbox::default());
    mine.updated += 1;
    mine.reviewers.clear();
    mine.reviewer_answers.insert("grace".into(), Verdict::Approved);
    mine.approved = true;
    mine.rounds = vec![bench.round("r1", "grace", 10, Verdict::Approved, "")];
    bench.pull_pr(&mine);
    assert_eq!(bench.news(), ["pull_request:q3 reviewed: approved by grace"]);
}

/// Only what's written here mentions them: on GitHub, `@you` is someone's account.
#[test]
fn a_mention_on_githubs_pull_request_counts_when_its_written_here() {
    let bench = Bench::new();
    let mut pr = PulledPullRequest { reviewers: vec!["grace".into()], ..bench.pr() };
    pr.comments = vec![bench.pr_said("c0", "ivan", 90, &you("@you @ada look"))];
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), NONE, "neither opened nor reviewed by them");
    let id = PullRequestId::hosted(1);
    bench.apply(hubie(), comment_on(id, None, "@you, is that the one?"));
    assert_eq!(bench.news(), ["pull_request:q1 Mentioned by hubie > @You, is that the one?"]);
    assert!(bench.entry(&Subject::PullRequest(id)).private);
    bench.apply(hubie(), comment_on(id, Some("a.rs"), "Or here, @you?"));
    assert_eq!(bench.news(), ["pull_request:q1 Mentioned by hubie > Or here, @You?"]);
    let unsent = || bench.hub.read(|read| read.unsent(Host::Github.key())).unwrap().len();
    assert_eq!(unsent(), 0);
    // What a pull brings leaves both where they are, and is no news.
    pr.updated += 1;
    pr.comments.push(bench.pr_said("c1", "ivan", 60, "Ready"));
    bench.pull_pr(&pr);
    assert_eq!(bench.news(), NONE);
    // What goes to GitHub goes as it was written; the reply reaches Hubie here.
    let applied = bench.apply(Role::Operator, comment_on(id, None, "That one, @hubie"));
    let tasks = bench.hub.read(crate::data::load).unwrap();
    let said = tasks.review(id).unwrap().request.timeline.iter().rev().find_map(|event| match &event.what {
        crate::model::PullRequestChange::Comment { text, private, .. } => Some((text.clone(), *private)),
        _ => None,
    });
    assert_eq!((said, unsent()), (Some(("That one, @hubie".into(), false)), 1));
    let told = crate::sync::effects(&tasks, &applied);
    let [crate::sync::Effect::ReviewNotify { to: Actor::Bot { id: to }, text, .. }] = &told[..] else {
        panic!("{told:?}")
    };
    assert_eq!((to.as_str(), text.ends_with("That one, @hubie")), ("hubie", true), "{text}");
    assert_eq!(bench.news(), NONE);
    // Posted for them it's their own words.
    bench.apply(hubie(), Op::ForOperator(Box::new(comment_on(id, None, "Thanks @you"))));
    assert_eq!(bench.news(), NONE);
}

#[test]
fn a_merge_on_github_is_its_tickets_news_unless_they_merged_it_here() {
    for here in [false, true] {
        let bench = Bench::new();
        let id = bench.watched();
        let mut pr = bench.pr();
        pr.author = Some("ada".into());
        pr.reviewers.clear();
        pr.title = "AH-1: work".into();
        bench.pull_pr(&pr);
        assert_eq!(bench.news(), NONE, "in review by their own pull request");
        if here {
            let review = PullRequestId::hosted(1);
            let merge = crate::hosted::github_edits::GithubEditAction::Merge { review };
            bench.hub.apply(&DataActor::Operator, &merge).unwrap();
            bench.send_all();
        }
        pr.updated += 1;
        pr.open = false;
        pr.merged = Some(MergeCommit { commit: "abc".into(), subject: "Work".into(), at: bench.now });
        bench.pull_pr(&pr);
        let task = bench.hub.read(|read| read.get::<Task>(&id.key())).unwrap().unwrap();
        assert_eq!(task.status, Status::Done);
        let told: &[&str] = if here { &[] } else { &["ticket:t1 moved to Done by GitHub"] };
        assert_eq!(bench.news(), told);
    }
}

#[test]
fn an_entry_goes_with_its_ticket_and_30_days_after_its_news_once_read() {
    let bench = Bench::new();
    let (first, second) = (bench.watched(), bench.watched());
    let work = bench.ticket(Role::Operator, Assignee::operator());
    bench.comment(hubie(), first, "One");
    bench.comment(hubie(), second, "Two");
    bench.ask(hubie(), work, "");
    assert_eq!(bench.inbox().entries.len(), 3);
    // With a ticket go its pull request's.
    bench.apply(Role::Operator, Op::Delete { id: work, with_subtasks: false });
    assert_eq!(bench.inbox().entries.len(), 2);
    bench.act(&InboxAction::Read(Subject::Ticket(first)));
    let stale = |after: i64| bench.hub.read(|read| stale(read, bench.hub.now() + after)).unwrap();
    assert!(stale(KEEP_READ - 60).is_empty());
    let old: Vec<String> = stale(KEEP_READ + 60).into_iter().collect();
    assert_eq!(old, [Subject::Ticket(first).to_string()], "the unread one stays");
    assert_eq!(prune(&bench.hub).unwrap(), 0);
}

#[test]
fn the_first_inbox_has_what_asks_something_now_and_is_made_once() {
    let bench = Bench::unobserved();
    let theirs = bench.ticket(hubie(), Assignee::operator());
    let asked = bench.ticket(hubie(), Assignee::Bot { id: "hubie".into() });
    bench.status(hubie(), asked, Status::Blocked, Some("@you which?"));
    let planned = bench.ticket(Role::Operator, Assignee::operator());
    bench.apply(hubie(), Op::WritePlan { id: planned, text: "Do it".into(), note: None });
    let done = bench.ticket(hubie(), Assignee::operator());
    bench.status(hubie(), done, Status::InReview, None);
    let reviewed = bench.ticket(Role::Operator, Assignee::operator());
    bench.status(Role::Operator, reviewed, Status::InDevelopment, None);
    bench.ask(hubie(), reviewed, "");
    let answered = bench.ticket(hubie(), Assignee::Bot { id: "hubie".into() });
    bench.comment(hubie(), answered, "@you ok?");
    bench.comment(Role::Operator, answered, "Yes");
    bench.pull_pr(&bench.pr());

    bench.hub.apply(&DataActor::App, &Seed).unwrap();
    let github = bench.entry(&Subject::PullRequest(PullRequestId::hosted(1)));
    assert_eq!(github.at, bench.now - 300, "dated when it last changed");
    let first = [
        "ticket:t2 Question by hubie > @You which?",
        "ticket:t3 PlanReady by hubie",
        "ticket:t4 ToReview by hubie",
        "pull_request:r1 ReviewRequested by hubie",
        "pull_request:q1 ReviewRequested by ivan",
    ];
    assert_eq!(bench.news(), first, "not {theirs}, which nobody asks about");
    bench.act(&InboxAction::DeleteRead(bench.subjects()));
    bench.hub.apply(&DataActor::App, &Seed).unwrap();
    assert_eq!(bench.inbox(), Inbox::default());
}

#[test]
fn entries_are_newest_first() {
    let bench = Bench::new();
    for (n, at) in [(1, 10), (2, 30), (3, 20)] {
        let news = News {
            subject: Subject::Ticket(TaskId(n)),
            what: What::Assigned,
            by: None,
            excerpt: String::new(),
            place: None,
            at,
            private: false,
        };
        bench.hub.apply(&DataActor::App, &InboxAction::Happened(news)).unwrap();
    }
    let at: Vec<i64> = bench.inbox().entries.iter().map(|entry| entry.at).collect();
    assert_eq!((at, bench.inbox().unread), (vec![30, 20, 10], 3));
}

fn thread_news(id: &str, what: What, excerpt: &str) -> InboxAction {
    InboxAction::Happened(News {
        subject: Subject::Thread(id.into()),
        what,
        by: None,
        excerpt: excerpt.into(),
        private: false,
        place: None,
        at: 5,
    })
}

#[test]
fn what_a_chat_asks_is_said_once_until_its_dealt_with() {
    let bench = Bench::new();
    let subject = Subject::Thread("t1".into());
    let app = |action: InboxAction| bench.hub.apply(&DataActor::App, &action).unwrap();
    let state = || (bench.entry(&subject).n, bench.entry(&subject).unread);
    let settled = |dealt_with| InboxAction::Settled { subject: subject.clone(), dealt_with };
    app(settled(true));
    assert_eq!(bench.inbox(), Inbox::default(), "nothing to settle");
    app(thread_news("t1", What::Asks, "Which\ncolor?"));
    app(thread_news("t1", What::AsksToUse { tool: "Bash".into() }, "cargo test"));
    assert_eq!(state(), (2, true));
    // Asked again after a restart, also once it was looked at or deleted.
    bench.act(&InboxAction::Read(subject.clone()));
    app(thread_news("t1", What::Asks, "Which color?"));
    app(thread_news("t1", What::AsksToUse { tool: "Bash".into() }, "cargo test"));
    assert_eq!(state(), (2, false));
    bench.act(&InboxAction::Delete(subject.clone()));
    app(thread_news("t1", What::Asks, "Which color?"));
    assert_eq!(bench.inbox(), Inbox::default());
    // Dealt with, the same question is a new one.
    app(settled(true));
    app(thread_news("t1", What::Asks, "Which color?"));
    assert_eq!(state(), (3, true));
    // Cut short, it stays unread; answered, it doesn't.
    app(settled(false));
    assert_eq!(state(), (3, true));
    app(settled(true));
    assert_eq!(state(), (3, false));
    // Only the app says so.
    bench.hub.apply(&DataActor::Operator, &settled(true)).unwrap_err();
    assert_eq!(subject.to_string().parse(), Ok(subject));
}

#[test]
fn a_chats_reply_leaves_what_the_operator_still_has_to_see() {
    let bench = Bench::new();
    let subject = Subject::Thread("t1".into());
    let app = |action: InboxAction| bench.hub.apply(&DataActor::App, &action).unwrap();
    let reply = || app(thread_news("t1", What::Replied, "Done"));
    let what = || bench.entry(&subject).what;

    // A failure, until it's seen.
    app(thread_news("t1", What::Failed, "Overloaded"));
    reply();
    assert_eq!((what(), bench.entry(&subject).n), (What::Failed, 1));
    bench.act(&InboxAction::Read(subject.clone()));
    reply();
    assert_eq!((what(), bench.entry(&subject).unread), (What::Replied, true));

    // A question takes the reply's place, and stays while it waits, read or deleted.
    app(thread_news("t1", What::Asks, "Which color?"));
    for seen in [InboxAction::Read(subject.clone()), InboxAction::Delete(subject.clone())] {
        bench.act(&seen);
        reply();
        assert_eq!(what(), What::Asks);
    }
    app(InboxAction::Settled { subject: subject.clone(), dealt_with: true });
    reply();
    assert_eq!((what(), bench.entry(&subject).unread, bench.entry(&subject).deleted), (What::Replied, true, false));

    // One deleted unread was dealt with.
    app(thread_news("t1", What::Failed, "Overloaded"));
    bench.act(&InboxAction::Delete(subject.clone()));
    reply();
    assert_eq!(what(), What::Replied);

    // What's done to the entries listed leaves the reply as it is.
    app(thread_news("t2", What::Failed, "Overloaded"));
    let other = Subject::Thread("t2".into());
    bench.act(&InboxAction::ReadAll(vec![other.clone()]));
    bench.act(&InboxAction::DeleteRead(vec![other.clone(), Subject::Thread("gone".into())]));
    assert!(bench.entry(&other).deleted);
    assert!(bench.entry(&subject).unread && !bench.entry(&subject).deleted);
}

#[test]
fn an_agent_that_goes_on_settles_only_its_own_news() {
    let bench = Bench::new();
    let id = bench.watched();
    let subject = Subject::Ticket(id);
    let settled = InboxAction::Settled { subject: subject.clone(), dealt_with: true };
    bench.comment(hubie(), id, "Look");
    bench.hub.apply(&DataActor::App, &settled).unwrap();
    assert!(bench.entry(&subject).unread);
    let failed = News {
        subject: subject.clone(),
        what: What::Failed,
        by: Some(Actor::Agent { thread: ThreadRef { repo: "/work".into(), id: "t1".into() } }),
        excerpt: "Overloaded".into(),
        private: false,
        place: None,
        at: bench.hub.now(),
    };
    bench.hub.apply(&DataActor::App, &InboxAction::Happened(failed)).unwrap();
    assert_eq!((bench.entry(&subject).n, bench.inbox().entries.len()), (2, 1), "it's the ticket's one entry");
    bench.hub.apply(&DataActor::App, &settled).unwrap();
    assert!(!bench.entry(&subject).unread);
}

#[test]
fn a_chat_thats_a_bots_now_or_gone_has_no_entry() {
    use ar_store::bots::BotAction;
    use ar_store::thread_data::ThreadAction;
    use ar_store::threads::{Participant, Participants, ThreadMeta};

    let bench = Bench::new();
    let app = |action: &dyn Action| bench.hub.apply(&DataActor::App, action).unwrap();
    let save = |id: &str, who: Participant| {
        let mut meta: ThreadMeta = serde_json::from_value(
            serde_json::json!({"id": id, "agent": "claude", "title": id, "created": 1, "updated": 1}),
        )
        .unwrap();
        meta.participants = Participants::started_by(who);
        app(&ThreadAction::Save { repo: "/work".into(), meta });
    };
    let subjects = || bench.inbox().entries.into_iter().map(|entry| entry.subject.to_string()).collect::<Vec<_>>();
    for id in ["a", "b"] {
        save(id, Participant::Operator);
        app(&thread_news(id, What::Asks, "Which?"));
    }
    app(&thread_news("hubie-home", What::Unavailable, "Codex is disabled"));
    assert_eq!(subjects().len(), 3);
    // Saved as it goes on, it stays.
    save("a", Participant::Operator);
    assert_eq!(subjects().len(), 3);
    assert!(bench.hub.read(gone).unwrap().is_empty());
    save("a", Participant::Bot("hubie".into()));
    assert_eq!(subjects(), ["thread:hubie-home", "thread:b"]);
    app(&ThreadAction::Delete { repo: "/work".into(), id: "b".into(), worktree: None });
    assert_eq!(subjects(), ["thread:hubie-home"]);
    app(&BotAction::Delete { id: "hubie".into(), at: 5 });
    assert_eq!(subjects(), NONE);
}
