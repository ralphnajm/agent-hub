use std::sync::Arc;

use ar_agents::AgentKind;
use ar_agents::delivery::{Addressee, Queued};
use ar_data::Hub;
use ar_store::bots::{BotStore, NewBot};
use ar_store::thread_data;

use super::*;
use crate::inbox::{self, InboxAction, InboxEntry, Place, Subject, What};

struct Bench {
    hub: Arc<Hub>,
    bots: BotStore,
    _dir: tempfile::TempDir,
}

const THREAD: &str = "t-maily";

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(Hub::in_memory().unwrap());
        inbox::observe(&hub);
        let bots = BotStore::new(hub.clone(), dir.path().join("bots"), dir.path().join("trash"));
        let new = NewBot { name: "Maily".into(), ..NewBot::default() };
        bots.create(&new, AgentKind::Hub, THREAD.into(), 0).unwrap();
        Self { hub, bots, _dir: dir }
    }

    #[allow(clippy::needless_pass_by_value)]
    fn apply(&self, actor: DataActor, op: Op) -> Result<Option<BotPostId>, String> {
        let action = BotPostAction::new(op);
        self.hub.apply(&actor, &action).map_err(|err| err.to_string())?;
        Ok(action.take())
    }

    fn send(&self, kind: PostKind, title: &str) -> BotPostId {
        let op = Op::Send { kind, title: title.into(), text: "Two **invoices**".into() };
        self.apply(maily(), op).unwrap().unwrap()
    }

    fn reply(&self, post: BotPostId, text: &str) -> Result<Option<BotPostId>, String> {
        self.apply(DataActor::Operator, Op::Reply { post, text: text.into() })
    }

    fn take(&self, post: BotPostId, reply: u32) -> Result<Option<BotPostId>, String> {
        let message = Queued {
            id: format!("{post}.{reply}"),
            text: self.post(post).told(reply),
            attachments: Vec::new(),
            images: Vec::new(),
            origin: Addressee::Inbox { post: post.0, reply }.into(),
            cards: Vec::new(),
            pauses: Vec::new(),
        };
        let queue = ThreadAction::Enqueue { repo: "/home/maily".into(), thread: THREAD.into(), message };
        self.apply(DataActor::App, Op::Take { post, reply, queue })
    }

    fn settle(&self, post: BotPostId, reply: u32, with: Settled) {
        self.apply(DataActor::App, Op::Settle { post, reply, with, ended: None }).unwrap();
    }

    fn post(&self, id: BotPostId) -> BotPost {
        self.hub.read(|read| get(read, id)).unwrap().unwrap()
    }

    fn entry(&self, id: BotPostId) -> InboxEntry {
        self.hub.read(|read| read.get(&Subject::Post(id).to_string())).unwrap().unwrap()
    }

    fn inbox(&self, action: &InboxAction) {
        self.hub.apply(&DataActor::Operator, action).unwrap();
    }

    fn queued(&self) -> usize {
        self.hub.read(|read| thread_data::queue(read, THREAD)).unwrap().items.len()
    }
}

fn maily() -> DataActor {
    DataActor::Bot { id: "maily".into() }
}

#[test]
fn each_post_is_an_entry_of_its_own() {
    let bench = Bench::new();
    let update = bench.send(PostKind::Update, "Mail today");
    let message = bench.send(PostKind::Message, "Mail is down");
    assert_eq!((update.key(), message.key()), ("bp1".into(), "bp2".into()));
    let entry = bench.entry(update);
    assert_eq!((entry.title.as_str(), entry.unread, entry.n), ("Mail today", true, 1));
    assert_eq!(entry.what, What::Posted { kind: PostKind::Update });
    assert_eq!(entry.by, Some(Actor::Bot { id: "maily".into() }));
    let inbox = bench.hub.read(inbox::load).unwrap();
    assert_eq!((inbox.entries.len(), inbox.unread, inbox.titles[&message].as_str()), (2, 2, "Mail is down"));
    // The same again takes nobody's place.
    bench.send(PostKind::Update, "Mail today");
    assert_eq!(bench.hub.read(inbox::load).unwrap().entries.len(), 3);
    assert_eq!(bench.entry(update).n, 1);
}

#[test]
fn a_reply_reaches_the_thread_once_and_only_its_answer_is_news() {
    let bench = Bench::new();
    let post = bench.send(PostKind::Update, "Mail today");
    bench.reply(post, " When are they due? ").unwrap();
    // Their own reply is no news, and marks it read.
    assert_eq!((bench.entry(post).unread, bench.entry(post).n), (false, 1));
    let still = |bench: &Bench| bench.hub.read(waiting).unwrap().len();
    assert_eq!((still(&bench), bench.queued()), (1, 0));
    bench.take(post, 1).unwrap();
    assert!(bench.take(post, 1).unwrap_err().contains("already taken"));
    assert_eq!((still(&bench), bench.queued()), (1, 1));

    bench.settle(post, 1, Settled::Answered("On Friday".into()));
    assert_eq!(still(&bench), 0);
    let entry = bench.entry(post);
    assert_eq!((entry.unread, entry.n, entry.excerpt.as_str()), (true, 2, "On Friday"));
    assert_eq!((entry.what, entry.place, entry.title.as_str()), (What::Replied, Some(Place::Reply(2)), "Mail today"));
    // What a command it left running comes to is one more answer; that it says nothing changes nothing.
    bench.settle(post, 1, Settled::Answered("Paid".into()));
    bench.settle(post, 1, Settled::NotNeeded);
    let stored = bench.post(post);
    assert_eq!(
        stored.replies.iter().map(|reply| reply.text.as_str()).collect::<Vec<_>>(),
        ["When are they due?", "On Friday", "Paid"]
    );
    assert_eq!(stored.replies[0].state, Some(ReplyState::Answered));

    bench.reply(post, "Thanks").unwrap();
    bench.take(post, 4).unwrap();
    bench.settle(post, 4, Settled::NotNeeded);
    assert_eq!((bench.entry(post).unread, bench.entry(post).n), (false, 3));
}

#[test]
fn only_who_may_does_and_a_deleted_bot_gets_no_reply() {
    let bench = Bench::new();
    let post = bench.send(PostKind::Update, "Mail today");
    let op = |text: &str| Op::Reply { post, text: text.into() };
    assert!(bench.apply(maily(), op("hm")).is_err());
    assert!(bench.reply(post, "  ").is_err());
    let send = || Op::Send { kind: PostKind::Update, title: "a".into(), text: "b".into() };
    for actor in [DataActor::Operator, DataActor::App, DataActor::Agent { thread: "t1".into() }] {
        assert!(bench.apply(actor, send()).is_err());
    }
    let settle = || Op::Settle { post, reply: 1, with: Settled::Stopped, ended: None };
    assert!(bench.apply(maily(), settle()).is_err());
    bench.bots.delete("maily", 5).unwrap();
    assert!(bench.reply(post, "Still there?").unwrap_err().contains("Maily was deleted"));
    assert!(bench.apply(maily(), send()).is_err());
    bench.bots.restore("maily").unwrap();
    bench.reply(post, "Still there?").unwrap();
}

#[test]
fn a_report_is_sent_unless_the_bot_sent_something_since() {
    let bench = Bench::new();
    let report = |after| {
        let op = Op::Report { bot: "maily".into(), title: "Mail".into(), text: "None".into(), after, ended: None };
        bench.apply(DataActor::App, op).unwrap()
    };
    let newest = || bench.hub.read(last).unwrap();
    assert_eq!(newest(), 0);
    assert_eq!(report(Some(0)), Some(BotPostId(1)));
    assert_eq!(newest(), 1);
    assert_eq!(report(Some(1)), Some(BotPostId(2)));
    assert_eq!(report(Some(1)), None);
    assert_eq!(bench.post(BotPostId(2)).kind, PostKind::Update);
    assert_eq!(report(None), Some(BotPostId(3)));
}

#[test]
fn a_post_stays_until_its_entry_is_deleted_and_goes_with_it() {
    let bench = Bench::new();
    let (kept, deleted) = (bench.send(PostKind::Update, "Kept"), bench.send(PostKind::Update, "Deleted"));
    bench.inbox(&InboxAction::ReadAll(vec![Subject::Post(kept), Subject::Post(deleted)]));
    bench.inbox(&InboxAction::Delete(Subject::Post(deleted)));
    let age = |id: BotPostId| {
        let mut entry = bench.entry(id);
        entry.at -= inbox::KEEP_READ + 1;
        entry
    };
    let old = [age(kept), age(deleted)];
    bench.hub.apply(&DataActor::App, &Write(old)).unwrap();
    assert_eq!(inbox::prune(&bench.hub).unwrap(), 1);
    assert_eq!(bench.post(kept).title, "Kept");
    assert!(bench.hub.read(|read| get(read, deleted)).unwrap().is_none());
    // Its number isn't given again.
    assert_eq!(bench.send(PostKind::Update, "Next"), BotPostId(3));
}

#[derive(Debug)]
struct Write([InboxEntry; 2]);

impl Action for Write {
    fn name(&self) -> &'static str {
        "test.write"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.0.iter().for_each(|entry| tx.put(entry));
        Ok(())
    }
}
