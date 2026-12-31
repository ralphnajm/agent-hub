use std::collections::BTreeMap;

use ar_data::Hub;

use super::*;
use crate::inbox::{self, InboxAction, What};
use crate::model::{Assignee, LineComment, ReviewAnswer, ReviewReply, Status, ThreadRef};
use crate::sync::{self, Effect};
use crate::{Applied, NewPullRequest, NewTask, PullRequestId, TaskAction, TaskId, Tasks};

/// A hub with the bots Hubie, Genie and Maily, its inbox watched.
struct Bench(Hub);

fn bot(id: &str) -> Role {
    Role::Bot { id: id.into() }
}

fn agent(id: &str) -> Role {
    Role::Agent { thread: ThreadRef { repo: "/work".into(), id: id.into() } }
}

fn name(actor: &Actor) -> String {
    match actor {
        Actor::Bot { id } => id.clone(),
        Actor::Agent { thread } => thread.id.clone(),
        other => format!("{other:?}"),
    }
}

/// What's told in `effects`, each as `<who>: <text>`.
fn told(effects: &[Effect]) -> Vec<String> {
    let mut told: Vec<String> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::BotComment { id, text, .. } => Some(format!("{id}: {text}")),
            Effect::Notify { to, text, .. } | Effect::ReviewNotify { to, text, .. } => {
                Some(format!("{}: {text}", name(to)))
            }
            Effect::Deliver { thread, text, .. }
            | Effect::AnswerComment { thread, text, .. }
            | Effect::ReviewDeliver { thread, text, .. }
            | Effect::ReviewDeliverQuiet { thread, text, .. }
            | Effect::ReviewRound { thread, text, .. }
            | Effect::ReviewBatch { thread, text, .. } => Some(format!("{}: {text}", thread.id)),
            _ => None,
        })
        .collect();
    told.sort();
    told
}

/// Who's told in `effects`, one for each time.
fn who(effects: &[Effect]) -> Vec<String> {
    told(effects).iter().filter_map(|line| Some(line.split_once(':')?.0.to_owned())).collect()
}

fn on(id: PullRequestId, thread: Option<u64>, path: Option<&str>, text: &str) -> Op {
    Op::ReviewComment {
        id,
        thread,
        text: Some(text.into()),
        resolve: None,
        path: path.map(str::to_owned),
        lines: None,
        code: None,
    }
}

const NOBODY: [&str; 0] = [];

impl Bench {
    fn new() -> Self {
        let hub = Hub::in_memory().unwrap();
        for (id, name) in [("hubie", "Hubie"), ("genie", "Genie"), ("maily", "Maily")] {
            crate::participants::store_bot(&hub, id, name);
        }
        inbox::observe(&hub);
        Self(hub)
    }

    fn apply(&self, role: Role, op: Op) -> (Applied, Tasks) {
        let actor = crate::data::actor(&role);
        let action = TaskAction::new(role, op);
        self.0.apply(&actor, &action).unwrap();
        action.take().unwrap()
    }

    /// What follows from `op`.
    fn does(&self, role: Role, op: Op) -> Vec<Effect> {
        let (applied, tasks) = self.apply(role, op);
        sync::effects(&tasks, &applied)
    }

    /// A ticket of `assignee`'s that `by` made.
    fn ticket(&self, by: Role, assignee: &str) -> TaskId {
        let assignee = Assignee::Bot { id: assignee.into() };
        let new =
            NewTask { title: "Work".into(), repo: Some("/work".into()), assignee, ready: true, ..NewTask::default() };
        self.apply(by, Op::Create(new)).0.created.unwrap()
    }

    fn say(&self, role: Role, id: TaskId, text: &str) -> Vec<Effect> {
        let text = mentions::resolve(text, &self.0.read(|read| Ok(mentionable(read).unwrap())).unwrap());
        self.does(role, Op::Comment { id, text })
    }

    fn block(&self, role: Role, id: TaskId, text: &str) {
        let text = mentions::resolve(text, &self.0.read(|read| Ok(mentionable(read).unwrap())).unwrap());
        self.apply(role, Op::SetStatus { id, status: Status::Blocked, comment: Some(text) });
    }

    /// Hubie's pull request on `ticket`, asked for in the thread `asker`.
    fn pull_request(&self, ticket: TaskId) -> PullRequestId {
        let review = NewPullRequest { title: "Look".into(), ticket: Some(ticket), ..NewPullRequest::default() };
        self.apply(agent("asker"), Op::RequestReview { review, texts: BTreeMap::new() }).0.review.unwrap()
    }

    fn watches(&self, id: TaskId) -> bool {
        let task = self.0.read(|read| read.get::<Task>(&id.key())).unwrap().unwrap();
        task.watchers.contains(&Party::operator())
    }

    /// The unread entries, as what happened to whom; they're read then.
    fn news(&self) -> Vec<(String, What, String)> {
        let entries = self.0.read(inbox::load).unwrap().entries;
        let all = entries.iter().map(|entry| entry.subject.clone()).collect();
        self.0.apply(&ar_data::Actor::Operator, &InboxAction::ReadAll(all)).unwrap();
        let unread = entries.into_iter().filter(|entry| entry.unread);
        unread.map(|entry| (entry.subject.to_string(), entry.what, entry.excerpt)).collect()
    }
}

#[test]
fn a_reply_on_a_ticket_reaches_a_bot_that_neither_owns_nor_watches_it_once() {
    let bench = Bench::new();
    let id = bench.ticket(bot("hubie"), "hubie");
    bench.say(bot("genie"), id, "@you, which color?");
    let reply = bench.say(Role::Operator, id, "Blue");
    let [genie, hubie] = &told(&reply)[..] else { panic!("{:?}", told(&reply)) };
    assert_eq!(
        genie,
        "genie: The operator replied to what you asked on AH-1 (Work): Blue\n\nIf you need more, ask on AH-1 with \
         task_comment, mentioning @you."
    );
    assert_eq!(hubie, "hubie: Comment on AH-1 from the operator: Blue");
    // They have their answer: the next comment isn't one, until they ask again.
    assert_eq!(who(&bench.say(Role::Operator, id, "By Friday")), ["hubie"]);
    bench.say(bot("genie"), id, "@you, light blue?");
    bench.say(agent("other"), id, "@you, and the font?");
    assert_eq!(who(&bench.say(Role::Operator, id, "Yes, and Inter")), ["genie", "hubie", "other"]);
}

#[test]
fn whoever_asked_and_hears_of_the_ticket_anyway_hears_the_reply_once() {
    let bench = Bench::new();
    let id = bench.ticket(bot("hubie"), "hubie");
    bench.apply(Role::App, Op::Start { id, thread: ThreadRef { repo: "/work".into(), id: "worker".into() } });
    bench.apply(bot("genie"), Op::SetWatch { id, watch: true });
    for role in [bot("hubie"), bot("genie"), agent("worker")] {
        bench.say(role, id, "@you, go on?");
    }
    assert_eq!(who(&bench.say(Role::Operator, id, "Yes")), ["genie", "hubie", "worker"]);
    // Mentioned in the reply, they're asked with it.
    bench.say(bot("maily"), id, "@you, mail them?");
    let reply = bench.say(Role::Operator, id, "Yes @Maily");
    assert_eq!(who(&reply), ["genie", "hubie", "maily", "worker"]);
    assert!(told(&reply)[2].contains("mentioned you on AH-1"), "{reply:?}");
}

#[test]
fn an_answer_to_a_blocked_ticket_reaches_whoever_asked_beside_its_owner_and_worker() {
    let bench = Bench::new();
    let id = bench.ticket(bot("hubie"), "hubie");
    bench.apply(Role::App, Op::Start { id, thread: ThreadRef { repo: "/work".into(), id: "worker".into() } });
    bench.block(bot("genie"), id, "Which vault, @you?");
    let answer = bench.say(Role::Operator, id, "Production, and @Maily tells them");
    assert_eq!(who(&answer), ["genie", "hubie", "maily", "worker"]);
    assert!(told(&answer)[0].ends_with("Its owner heard it too, and moves it on."), "{answer:?}");
    // Asked by the owner or the worker themselves, they hear it once.
    for role in [bot("hubie"), agent("worker")] {
        bench.block(role, id, "And the old key, @you?");
        assert_eq!(who(&bench.say(Role::Operator, id, "Out")), ["hubie", "worker"]);
    }
}

#[test]
fn a_reply_after_the_ticket_moved_on_still_reaches_whoever_asked_but_no_agent_thats_been_replaced() {
    let bench = Bench::new();
    let id = bench.ticket(bot("hubie"), "hubie");
    let start = |thread: &str| Op::Start { id, thread: ThreadRef { repo: "/work".into(), id: thread.into() } };
    bench.apply(Role::App, start("first"));
    bench.say(agent("first"), id, "@you, which way?");
    bench.block(bot("genie"), id, "Which vault, @you?");
    bench.apply(bot("hubie"), Op::SetStatus { id, status: Status::ToDo, comment: None });
    bench.apply(Role::App, start("second"));
    assert_eq!(who(&bench.say(Role::Operator, id, "Left")), ["genie", "hubie", "second"]);
}

#[test]
fn commenting_makes_the_operator_a_watcher_who_hears_the_bots_answer_until_they_stop() {
    let bench = Bench::new();
    let id = bench.ticket(bot("hubie"), "hubie");
    bench.say(bot("hubie"), id, "Started");
    assert!(!bench.watches(id));
    assert_eq!(bench.news(), []);
    bench.say(Role::Operator, id, "How far is it?");
    assert!(bench.watches(id));
    assert_eq!(bench.news(), [], "their own comment is no news");
    bench.say(bot("hubie"), id, "Halfway");
    assert_eq!(bench.news(), [("ticket:t1".into(), What::Commented, "Halfway".into())]);
    bench.apply(Role::Operator, Op::SetWatcher { id, party: Party::operator(), watch: false });
    bench.say(bot("hubie"), id, "Nearly");
    assert_eq!((bench.watches(id), bench.news()), (false, Vec::new()));
}

#[test]
fn work_watched_for_the_operator_is_news_to_them_when_its_done() {
    let bench = Bench::new();
    let id = bench.ticket(bot("hubie"), "hubie");
    let other = bench.ticket(bot("hubie"), "hubie");
    bench.apply(bot("hubie"), Op::SetWatcher { id, party: Party::operator(), watch: true });
    assert_eq!(bench.news(), []);
    for id in [id, other] {
        bench.apply(bot("hubie"), Op::Complete { id, outcome: "Sent".into() });
    }
    assert_eq!(bench.news(), [("ticket:t1".into(), What::Moved { to: Status::Done }, "Sent".into())]);
}

#[test]
fn a_mention_on_a_pull_request_is_an_entry_and_the_reply_reaches_whoever_asked() {
    let bench = Bench::new();
    let id = bench.pull_request(bench.ticket(bot("hubie"), "hubie"));
    let entry = |what, said: &str| vec![("pull_request:r1".to_owned(), what, said.to_owned())];
    // It's Hubie's, so what's said there is no news to the operator, but for what asks them.
    bench.does(bot("genie"), on(id, None, None, "Nice"));
    assert_eq!(bench.news(), []);
    bench.does(bot("genie"), on(id, None, None, "@you, is the name right?"));
    assert_eq!(bench.news(), entry(What::Mentioned, "@You, is the name right?"));
    let reply = bench.does(Role::Operator, on(id, None, None, "It is"));
    assert_eq!(bench.news(), []);
    // Its author, its reviewer and whoever asked, each once.
    assert_eq!(who(&reply), ["asker", "genie", "hubie"]);
    assert_eq!(who(&bench.does(Role::Operator, on(id, None, None, "And short"))), ["asker", "hubie"]);

    // On a line it's by thread: what's said elsewhere isn't the reply.
    bench.does(bot("genie"), on(id, None, Some("src/a.rs"), "Keep this, @you?"));
    assert_eq!(bench.news(), entry(What::Mentioned, "Keep this, @You?"));
    assert_eq!(who(&bench.does(Role::Operator, on(id, None, None, "Later"))), ["asker", "hubie"]);
    let reply = bench.does(Role::Operator, on(id, Some(1), None, "Yes"));
    assert_eq!(who(&reply), ["asker", "genie"]);
    assert_eq!(
        told(&reply)[1],
        "genie: The operator commented on pull request PR-1 (Look)\n\nIn thread 1 (src/a.rs): Yes\n\nAnswer there with \
         pull_request_comment, if it needs an answer."
    );
    // The author asking hears it once, as the author.
    bench.does(agent("asker"), on(id, Some(1), None, "All of it, @you?"));
    assert_eq!(bench.news(), entry(What::Mentioned, "All of it, @You?"));
    assert_eq!(who(&bench.does(Role::Operator, on(id, Some(1), None, "All"))), ["asker"]);
}

#[test]
fn a_review_replies_to_those_who_asked_with_its_words() {
    let bench = Bench::new();
    let id = bench.pull_request(bench.ticket(bot("hubie"), "hubie"));
    bench.does(bot("genie"), on(id, None, None, "Ship it, @you?"));
    bench.does(bot("maily"), on(id, None, Some("src/a.rs"), "Keep this, @you?"));
    // Hubie asks too, and would hear only the verdict as whose ticket it is.
    bench.does(bot("hubie"), on(id, None, None, "Today, @you?"));
    let answer = ReviewAnswer {
        verdict: Verdict::ChangesRequested,
        comment: Some("Not yet".into()),
        line_comments: vec![LineComment::on("src/b.rs".into(), None, "Rename it".into(), None)],
        replies: vec![ReviewReply { thread: 1, text: "Drop it".into(), resolve: false, private: false }],
    };
    let effects = bench.does(Role::Operator, Op::Answer { id, answer });
    assert_eq!(who(&effects), ["asker", "genie", "hubie", "maily"]);
    let told = told(&effects);
    assert!(told[1].contains("(Look): changes requested\n\nNot yet\n\n") && !told[1].contains("Drop it"), "{told:?}");
    assert!(told[2].contains("Not yet"), "{told:?}");
    assert!(told[3].contains("In thread 1 (src/a.rs): Drop it") && !told[3].contains("Not yet"), "{told:?}");
}

#[test]
fn a_bot_mentioned_on_a_pull_request_hears_of_it_once() {
    let bench = Bench::new();
    let id = bench.pull_request(bench.ticket(bot("hubie"), "hubie"));
    let effects = bench.does(Role::Operator, on(id, None, None, "@Genie and @hubie, look"));
    assert_eq!(who(&effects), ["asker", "genie", "hubie"]);
    assert!(told(&effects)[1].ends_with("@genie and @hubie, look"), "{effects:?}");
    let effects = bench.does(bot("hubie"), on(id, None, Some("src/a.rs"), "@genie here"));
    assert_eq!(who(&effects), ["asker", "genie"]);
    // Nobody hears what they said themselves.
    assert_eq!(who(&bench.does(agent("asker"), on(id, None, None, "`@genie` is a name"))), ["hubie"]);
    assert_eq!(bench.news().len(), NOBODY.len());
}
