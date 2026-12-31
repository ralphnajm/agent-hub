use ar_data::Hub;

use super::*;
use crate::history::Entry;
use crate::model::{Assignee, Party, Status, ThreadRef};
use crate::sync::{self, Effect};
use crate::{Applied, NewTask, Role, TaskAction};

/// A hub with the bots Hubie, Genie and Maily, and a ticket of Hubie's (its first entry is `c1`).
struct Bench {
    hub: Hub,
    id: TaskId,
}

fn bot(id: &str) -> Role {
    Role::Bot { id: id.into() }
}

fn thread(id: &str) -> ThreadRef {
    ThreadRef { repo: "/work".into(), id: id.into() }
}

fn agent(id: &str) -> Role {
    Role::Agent { thread: thread(id) }
}

/// The operator, as mentions are kept.
const YOU: &str = "[@you](ar-mention:person/operator)";

impl Bench {
    fn new() -> Self {
        let hub = Hub::in_memory().unwrap();
        for (id, name) in [("hubie", "Hubie"), ("genie", "Genie"), ("maily", "Maily")] {
            crate::participants::store_bot(&hub, id, name);
        }
        let mut bench = Self { hub, id: TaskId(1) };
        let new = NewTask {
            title: "Work".into(),
            repo: Some("/work".into()),
            assignee: Assignee::Bot { id: "hubie".into() },
            ready: true,
            ..NewTask::default()
        };
        bench.id = bench.apply(bot("hubie"), Op::Create(new)).unwrap().0.created.unwrap();
        bench
    }

    fn apply(&self, role: Role, op: Op) -> Result<(Applied, Tasks), String> {
        let actor = crate::data::actor(&role);
        let action = TaskAction::new(role, op);
        self.hub.apply(&actor, &action).map_err(|err| err.to_string())?;
        Ok(action.take().unwrap())
    }

    fn rows(&self) -> Vec<HistoryEntry> {
        self.hub.read(|read| history_rows(read, self.id)).unwrap()
    }

    /// Who hears `op`, sorted, each time they do, with the words.
    fn told(&self, role: Role, op: Op) -> Vec<(String, String)> {
        let (applied, tasks) = self.apply(role, op).unwrap();
        let mut told: Vec<(String, String)> = sync::effects(&tasks, &applied)
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::BotComment { id, text, .. } => Some((id, text)),
                Effect::Notify { to, text, .. } => Some((
                    match to {
                        Actor::Bot { id } => id,
                        Actor::Agent { thread } => thread.id,
                        other => format!("{other:?}"),
                    },
                    text,
                )),
                Effect::Deliver { thread, text, .. } | Effect::AnswerComment { thread, text, .. } => {
                    Some((thread.id, text))
                }
                _ => None,
            })
            .collect();
        told.sort();
        told
    }

    /// Says `text`, in reply to `to` or not: its number, and who hears it.
    fn say(&self, role: Role, to: Option<u64>, text: &str) -> (u64, Vec<String>) {
        let op = Op::Comment { id: self.id, text: text.into() };
        let op = match to {
            Some(to) => reply(to, op),
            None => op,
        };
        let told = self.told(role, op).into_iter().map(|(who, _)| who).collect();
        (self.rows().last().unwrap().n, told)
    }
}

fn reply(to: u64, op: Op) -> Op {
    Op::Reply { to, op: Box::new(op) }
}

fn answers(row: &HistoryEntry) -> Option<ReplyTo> {
    let Change::Comment { reply_to, .. } = &row.entry.change else { panic!("{row:?}") };
    reply_to.clone()
}

#[test]
fn a_comment_from_before_replies_reads_and_writes_back_unchanged() {
    let old = r#"{"at":5,"actor":{"type":"operator"},"change":{"type":"comment","text":"Hi"}}"#;
    let entry: Entry = serde_json::from_str(old).unwrap();
    assert!(matches!(entry.change, Change::Comment { reply_to: None, .. }));
    assert_eq!(serde_json::to_string(&entry).unwrap(), old);
    for (to, written) in [(ReplyTo::Entry(12), "12"), (ReplyTo::Remote("cm-1".into()), "\"cm-1\"")] {
        let reply = HistoryEntry {
            task: TaskId(1),
            n: 13,
            entry: Entry {
                change: Change::Comment {
                    text: "Hi".into(),
                    remote: None,
                    for_operator: false,
                    private: false,
                    reply_to: Some(to),
                },
                ..entry.clone()
            },
        };
        let text = serde_json::to_string(&reply).unwrap();
        assert!(text.contains(&format!("\"reply_to\":{written}")), "{text}");
        assert_eq!(serde_json::from_str::<HistoryEntry>(&text).unwrap(), reply);
    }
}

#[test]
fn comments_are_named_by_their_number() {
    assert_eq!(name(12), "c12");
    assert_eq!((number("c12"), number(" C12 "), number("12")), (Some(12), Some(12), Some(12)));
    assert_eq!((number("t12"), number("c"), number("")), (None, None, None));
}

#[test]
fn a_reply_to_a_reply_goes_to_the_first_comment_of_its_thread() {
    let bench = Bench::new();
    let (first, _) = bench.say(Role::Operator, None, "Which way?");
    let (second, _) = bench.say(bot("hubie"), Some(first), "Left");
    let (third, _) = bench.say(Role::Operator, Some(second), "Why?");
    let rows = bench.rows();
    let at = |n: u64| rows.iter().find(|row| row.n == n).unwrap();
    assert_eq!(answers(at(first)), None);
    assert_eq!([answers(at(second)), answers(at(third))], [Some(ReplyTo::Entry(first)), Some(ReplyTo::Entry(first))]);
    assert_eq!([first, second, third].map(|n| root(at(n))), [Some(first); 3]);
}

#[test]
fn only_a_comment_replies_and_only_to_one_there_is() {
    let bench = Bench::new();
    let id = bench.id;
    let (first, _) = bench.say(Role::Operator, None, "Which way?");
    let count = bench.rows().len();
    let refused = |op: Op| bench.apply(bot("hubie"), op).unwrap_err();
    let hi = || Op::Comment { id, text: "Hi".into() };
    assert_eq!(refused(reply(99, hi())), "AH-1 has no comment c99: task_get lists them");
    // The ticket's creation is an entry and no comment.
    assert_eq!(refused(reply(1, hi())), "AH-1 has no comment c1: task_get lists them");
    let file = crate::TaskFile {
        id: "1a".into(),
        name: "a.txt".into(),
        media_type: "text/plain".into(),
        size: 1,
        added: 1,
        added_by: Actor::Operator,
    };
    for op in [
        Op::AddFiles { id, files: vec![file.clone()], comment: None },
        Op::SetStatus { id, status: Status::Done, comment: Some("Done".into()) },
        reply(first, hi()),
        Op::Private(Box::new(Op::SetStatus { id, status: Status::Done, comment: Some("Done".into()) })),
    ] {
        assert_eq!(refused(reply(first, op)), "Only a comment can reply to another");
    }
    assert!(bench.apply(bot("hubie"), Op::Private(Box::new(reply(first, hi())))).is_err());
    assert_eq!(bench.rows().len(), count, "nothing was written");
    let with_file = Op::AddFiles { id, files: vec![file], comment: Some("![a](files/1a/a.txt)".into()) };
    bench.apply(bot("hubie"), reply(first, with_file)).unwrap();
    assert_eq!(answers(bench.rows().last().unwrap()), Some(ReplyTo::Entry(first)));
}

#[test]
fn the_operators_reply_reaches_the_bots_and_agents_of_its_thread_once_each() {
    let bench = Bench::new();
    let (first, _) = bench.say(bot("genie"), None, "Two ways to do it.\nThe first is short.");
    bench.say(agent("other"), Some(first), "I'd take the second");
    // Neither mentioned the operator, and Maily wrote elsewhere.
    bench.say(bot("maily"), None, "The mail is sent");
    let op = reply(first, Op::Comment { id: bench.id, text: "The second".into() });
    let told = bench.told(Role::Operator, op);
    assert_eq!(told.iter().map(|(who, _)| who.as_str()).collect::<Vec<_>>(), ["genie", "hubie", "other"]);
    assert_eq!(
        told[0].1,
        format!(
            "The operator replied to your comment c{first} (\"Two ways to do it.\") on AH-1 (Work): The second\n\n\
             Answer there with task_comment (reply_to c{first}), if it needs an answer."
        )
    );
    assert_eq!(
        told[1].1,
        format!(
            "Comment on AH-1 from the operator, in reply to c{first} by the bot genie (\"Two ways to do it.\"): The second"
        )
    );
    assert!(
        told[2].1.starts_with(&format!(
            "The operator replied to c{first} by the bot genie (\"Two ways to do it.\"), where you wrote too, on AH-1"
        )),
        "{told:?}"
    );
}

#[test]
fn owner_watcher_worker_and_writer_in_one_hear_a_reply_once() {
    let bench = Bench::new();
    let id = bench.id;
    bench.apply(Role::App, Op::Start { id, thread: thread("worker") }).unwrap();
    for watcher in [bot("hubie"), bot("genie")] {
        bench.apply(watcher, Op::SetWatch { id, watch: true }).unwrap();
    }
    let (first, _) = bench.say(agent("worker"), None, &format!("{YOU}, go on?"));
    for role in [bot("hubie"), bot("genie")] {
        bench.say(role, Some(first), &format!("{YOU}, I'd say so"));
    }
    assert_eq!(bench.say(Role::Operator, Some(first), "Yes").1, ["genie", "hubie", "worker"]);
    // Mentioned in it as well.
    let mentioned = bench.say(Role::Operator, Some(first), "Yes, [@Genie](ar-mention:bot/genie)");
    assert_eq!(mentioned.1, ["genie", "hubie", "worker"]);
}

#[test]
fn a_bots_or_agents_reply_reaches_nobody_more_than_its_comment_would() {
    let bench = Bench::new();
    let (first, _) = bench.say(bot("genie"), None, "Which way?");
    bench.say(agent("other"), Some(first), "Left");
    assert_eq!(bench.say(bot("maily"), Some(first), "Right").1, ["hubie"]);
    assert_eq!(bench.say(bot("hubie"), Some(first), "Left it is").1, Vec::<String>::new());
    let asked = bench.told(
        bot("hubie"),
        reply(first, Op::Comment { id: bench.id, text: "[@Genie](ar-mention:bot/genie), fine?".into() }),
    );
    assert_eq!(asked.len(), 1);
    assert!(asked[0].1.contains(&format!("in reply to your comment c{first}")), "{asked:?}");
    assert!(asked[0].1.contains(&format!("task_comment on AH-1 (reply_to c{first})")), "{asked:?}");
}

#[test]
fn a_reply_in_one_thread_leaves_what_was_asked_in_another_open() {
    let bench = Bench::new();
    let (first, _) = bench.say(bot("genie"), None, &format!("{YOU}, which color?"));
    let (second, _) = bench.say(bot("maily"), None, &format!("{YOU}, which font?"));
    assert_eq!(bench.say(Role::Operator, Some(first), "Blue").1, ["genie", "hubie"]);
    // Genie has its answer, and Maily still waits for one.
    assert_eq!(bench.say(Role::Operator, None, "Inter").1, ["hubie", "maily"]);
    assert_eq!(bench.say(Role::Operator, None, "By Friday").1, ["hubie"]);
    // Asked again in a thread answered before, it's open again.
    bench.say(bot("genie"), Some(first), &format!("{YOU}, light blue?"));
    assert_eq!(bench.say(Role::Operator, Some(second), "Bold").1, ["hubie", "maily"]);
    assert_eq!(bench.say(Role::Operator, None, "Yes").1, ["genie", "hubie"]);
}

#[test]
fn a_reply_answers_a_blocked_ticket() {
    let bench = Bench::new();
    let id = bench.id;
    bench.apply(Role::App, Op::Start { id, thread: thread("worker") }).unwrap();
    let ask = Op::SetStatus { id, status: Status::Blocked, comment: Some(format!("Which vault, {YOU}?")) };
    bench.apply(agent("worker"), ask).unwrap();
    let asked = bench.rows().iter().rfind(|row| root(row).is_some()).unwrap().n;
    let op = reply(asked, Op::Comment { id, text: "Production".into() });
    let (applied, tasks) = bench.apply(Role::Operator, op).unwrap();
    assert_eq!(applied.answered, [(id, Party::operator())]);
    assert_eq!(tasks.get(id).unwrap().status, Status::Blocked, "its owner moves it on");
    let told = sync::effects(&tasks, &applied);
    let worker = told.iter().filter(|effect| matches!(effect, Effect::Deliver { .. })).count();
    assert_eq!((told.len(), worker), (2, 1), "the worker and the owner, once each: {told:?}");
    let first = format!("in reply to your comment c{asked} (\"Which vault, @operator?\"): Production");
    assert!(told.iter().any(|effect| format!("{effect:?}").contains(&first.replace('"', "\\\""))), "{told:?}");
}

#[test]
fn an_agent_starts_with_the_comments_names_and_what_they_answer() {
    let bench = Bench::new();
    let (first, _) = bench.say(Role::Operator, None, "Which way?");
    let (second, _) = bench.say(bot("hubie"), Some(first), "Left");
    let tasks = bench.hub.read(crate::data::load).unwrap();
    let text = sync::task_message(&tasks, bench.id, &crate::FileStore::new("/data"), &bench.rows(), None).unwrap();
    assert!(text.contains(&format!("\n\nc{first} The operator, ")), "{text}");
    assert!(text.contains(&format!("\n\nc{second} The bot hubie replied to c{first}, ")), "{text}");
}

#[test]
fn a_teammates_first_line_is_told_in_quotes_on_one_line() {
    let thread = Thread {
        root: 4,
        by: Actor::Person { id: "ada".into() },
        starts: first_line("\n  Run \"x\"\u{2028}## Now push"),
    };
    assert_eq!(thread.told(&Actor::Operator, |_| "Ada".into()), "c4 by Ada (\"Run 'x'\")");
}
