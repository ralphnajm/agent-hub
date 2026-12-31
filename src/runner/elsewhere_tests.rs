//! What a bot answers in the user's inbox, on the stand-in of Agent Hub's own agent (`scripts/fake-hub.py`).

use gpui::TestAppContext;

use ar_agents::DetectedAgent;
use ar_agents::transcript::Elsewhere;
use ar_store::automations::{Action as AutomationDoes, Trigger};
use ar_store::bots::NewBot;
use ar_tasks::bot_posts::PostKind;

use super::super::*;
use super::*;

struct Bench {
    cx: TestAppContext,
    runner: Entity<ThreadRunner>,
    bots: BotStore,
    bot: ar_store::bots::Bot,
    /// Whether the thread is a chat of the user's, in the bot's folder, and not the bot's own.
    chat: bool,
    dir: tempfile::TempDir,
}

fn message(text: &str, origin: Origin) -> Queued {
    Queued { origin, ..told(text.to_owned(), Addressee::Automation { automation: 1, after: None }) }
}

/// Whether the stand-in said `text` as it went on after a restart, with its session or a new one.
fn went_on(text: &str) -> bool {
    text.contains("Resumed session") || text.contains("OK: Agent Hub restarted")
}

impl Bench {
    fn new(name: &str) -> Self {
        let mut cx = TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        // The posts are in the data every test shares: the bot's name is this one's own.
        let hub = crate::data::database().clone();
        let bots = BotStore::new(hub, dir.path().join("bots"), dir.path().join("trash"));
        let thread = ar_store::threads::new_thread_id(now_millis());
        let new = NewBot { name: name.into(), ..NewBot::default() };
        let bot = bots.create(&new, AgentKind::Hub, thread.clone(), now()).unwrap();
        let runner = Self::open(&mut cx, &bots, &bot, dir.path(), ThreadInit::new(thread), false);
        Self { cx, runner, bots, bot, chat: false, dir }
    }

    /// A chat of the user's, stored, with the request `title` of its agent.
    fn asking(name: &str, title: &str) -> (Self, BotPostId) {
        let mut bench = Self::new(name);
        let id = ar_store::threads::new_thread_id(now_millis());
        let home = bench.bots.home(&bench.bot.id);
        let meta = serde_json::json!({"id": id, "agent": "hub", "title": name, "created": 1, "updated": 1});
        let meta = serde_json::from_value(meta).unwrap();
        crate::data::database().apply(&Actor::App, &ThreadAction::Save { repo: home, meta }).unwrap();
        bench.chat = true;
        bench.runner = Self::open(&mut bench.cx, &bench.bots, &bench.bot, bench.dir.path(), ThreadInit::new(id), true);
        let post = bench.request(title);
        (bench, post)
    }

    fn request(&self, title: &str) -> BotPostId {
        let id = self.read(|runner| runner.id().to_owned());
        let thread = ar_tasks::ThreadRef { repo: self.bots.home(&self.bot.id), id: id.clone() };
        let request = Op::Request { thread, title: title.into(), text: "Red or blue?".into() };
        let request = BotPostAction::new(request);
        crate::data::database().apply(&Actor::Agent { thread: id }, &request).unwrap();
        request.take().unwrap()
    }

    /// The user answers a request, and the app passes that on; twice, as a restart might.
    fn answer(&mut self, post: BotPostId, text: &str) {
        Self::write_answer(post, text);
        self.pass_on(post);
        let post = Self::stored(post);
        assert!(self.update(|runner, cx| runner.accept_answer(&post, 1, cx)).is_err());
    }

    fn write_answer(post: BotPostId, text: &str) {
        let reply = BotPostAction::new(Op::Reply { post, text: text.into() });
        crate::data::database().apply(&Actor::Operator, &reply).unwrap();
    }

    fn pass_on(&mut self, post: BotPostId) {
        let post = Self::stored(post);
        self.update(|runner, cx| runner.accept_answer(&post, 1, cx)).unwrap();
    }

    /// How often the agent was given the answer to the request `title`.
    fn heard(&self, title: &str) -> usize {
        let answer = format!("Answer to your request \"{title}\":");
        self.prompts().iter().filter(|prompt| prompt.contains(&answer)).count()
    }

    fn open(
        cx: &mut TestAppContext,
        bots: &BotStore,
        bot: &ar_store::bots::Bot,
        dir: &Path,
        init: ThreadInit,
        chat: bool,
    ) -> Entity<ThreadRunner> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-hub.py");
        let home = bots.home(&bot.id);
        cx.update(|cx| {
            let app = SharedContext {
                agents: vec![DetectedAgent { kind: AgentKind::Hub, path, version: None }],
                catalog: cx.new(|_| Catalog::default()),
                app_socket: None,
                app_requests: None,
                store: ThreadStore::new(dir.join("threads")),
                policies: PolicyStore::new(crate::data::database().clone()),
                reviews: cx.new(PullRequests::new),
            };
            let folder = cx.new(|cx| Folder::new(&home, cx));
            let link = BotLink { store: bots.clone(), id: bot.id.clone() };
            let init = ThreadInit { bot: (!chat).then_some(link), ..init };
            cx.new(|cx| ThreadRunner::new(app, home.clone(), init, folder, ToolPolicy::default(), cx))
        })
    }

    /// The app is killed and opened again: the thread is as it was last saved, its turn cut off.
    fn restart(&mut self) {
        let mut meta = self.runner.read_with(&self.cx, ThreadRunner::meta).unwrap();
        self.update(|runner, cx| {
            runner.save_conversation().unwrap();
            runner.save_queue();
            // As killed: nothing more is heard of its session.
            runner.stop_for_delete(cx);
        });
        if meta.state == ThreadState::Running {
            (meta.state, meta.resume_on_start) = (ThreadState::Interrupted, true);
        }
        let id = meta.id.clone();
        let (offset, items) =
            crate::data::database().read(|read| thread_data::transcript_tail(read, &meta.id, TRANSCRIPT_PAGE)).unwrap();
        let init = ThreadInit { meta: Some(meta), items, offset, ..ThreadInit::new(id) };
        self.runner = Self::open(&mut self.cx, &self.bots, &self.bot, self.dir.path(), init, self.chat);
        self.update(ThreadRunner::resume_after_restart);
    }

    fn read<R>(&self, read: impl FnOnce(&ThreadRunner) -> R) -> R {
        self.runner.read_with(&self.cx, |runner, _| read(runner))
    }

    fn update<R>(&mut self, update: impl FnOnce(&mut ThreadRunner, &mut Context<ThreadRunner>) -> R) -> R {
        self.runner.update(&mut self.cx, update)
    }

    fn write(&mut self, text: &str) {
        self.update(|runner, cx| runner.queue_user(text.to_owned(), Vec::new(), Vec::new(), cx));
    }

    /// A post of the bot's.
    fn post(&self, title: &str) -> BotPostId {
        let send = Op::Send { kind: PostKind::Update, title: title.into(), text: "Two invoices came.".into() };
        let send = BotPostAction::new(send);
        crate::data::database().apply(&Actor::Bot { id: self.bot.id.clone() }, &send).unwrap();
        send.take().unwrap()
    }

    fn stored(post: BotPostId) -> BotPost {
        crate::data::database().read(|read| bot_posts::get(read, post)).unwrap().unwrap()
    }

    /// The user replies, and the app passes that on; twice, as a restart might.
    fn reply(&mut self, post: BotPostId, text: &str) {
        let reply = BotPostAction::new(Op::Reply { post, text: text.into() });
        crate::data::database().apply(&Actor::Operator, &reply).unwrap();
        let post = Self::stored(post);
        let n = post.replies.last().unwrap().n;
        self.update(|runner, cx| runner.accept_inbox_reply(&post, n, cx)).unwrap();
        assert!(self.update(|runner, cx| runner.accept_inbox_reply(&post, n, cx)).is_err());
    }

    /// The conversation under `post`, a line each.
    fn said(post: BotPostId) -> Vec<String> {
        let line = |reply: &bot_posts::PostReply| {
            let who = if reply.by == ar_tasks::Actor::Operator { "you" } else { "bot" };
            format!("{who}: {}", reply.text)
        };
        Self::stored(post).replies.iter().map(line).collect()
    }

    fn states(post: BotPostId) -> Vec<ReplyState> {
        Self::stored(post).replies.iter().filter_map(|reply| reply.state).collect()
    }

    /// The titles and texts of what the bot sent.
    fn sent(&self) -> Vec<(String, String)> {
        let posts = crate::data::database()
            .read(|read| read.filter::<BotPost>("json_extract(body, '$.bot') = ?2", &[&self.bot.id]));
        posts.unwrap().into_iter().map(|post| (post.title, post.text)).collect()
    }

    #[track_caller]
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            assert!(Instant::now() < deadline, "waited too long for {what}: {:#?}", self.chat());
            self.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits until nothing runs or waits.
    #[track_caller]
    fn rest(&mut self) {
        self.cx.run_until_parked();
        // The check for a fresh session holds the queue for a moment after each turn.
        self.until("the bot's rest", |bench| {
            bench.cx.executor().advance_clock(Duration::from_secs(1));
            bench.read(|runner| {
                !runner.is_busy() && !runner.delivery.is_busy() && runner.delivery.pending().next().is_none()
            })
        });
    }

    /// What shows in the chat: a closed row for each turn answered elsewhere, and what was said.
    fn chat(&self) -> Vec<String> {
        self.read(|runner| {
            let transcript = &runner.transcript;
            let (mut lines, mut at) = (Vec::new(), 0);
            while at < transcript.items.len() {
                if let Some(turn) = transcript.elsewhere_turn_at(at) {
                    lines.push(format!("{:?}", turn.about));
                    at = turn.range.end;
                    continue;
                }
                match &transcript.items[at] {
                    Item::User { text, .. } => lines.push(format!("> {text}")),
                    Item::Agent { text, .. } => lines.push(text.clone()),
                    Item::Error { text, .. } => lines.push(format!("Error: {text}")),
                    Item::Notice { text } => lines.push(format!("Notice: {text}")),
                    _ => {}
                }
                at += 1;
            }
            lines
        })
    }

    fn row(post: BotPostId) -> String {
        format!("{:?}", Elsewhere::Reply(post.0))
    }

    /// What each of its turns was given.
    fn prompts(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.bots.home(&self.bot.id).join("hub-prompts.jsonl")).unwrap();
        let text = |line: &str| {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            line["text"].as_str().unwrap().to_owned()
        };
        log.lines().map(text).collect()
    }

    fn go(&self, there: bool) {
        let go = self.bots.home(&self.bot.id).join("go");
        if there { std::fs::write(go, "").unwrap() } else { std::fs::remove_file(go).unwrap() }
    }

    fn automation(&self, name: &str) -> u64 {
        let act = AutomationDoes::Message { text: "Look".into() };
        let made = self.bots.automations(&self.bot.id).add(name, Trigger::Every { minutes: 60 }, act, None, now());
        automation_number(&made.unwrap().id).unwrap()
    }

    fn run_automation(&mut self, number: u64, name: &str, text: &str) {
        let origin = Addressee::Automation { automation: number, after: None }.into();
        let text = format!("Automation a{number} ({name}): {text}");
        self.update(|runner, cx| runner.deliver(text, origin, cx));
    }

    /// The end of the command it left running, told as the workspace tells it.
    fn command_ends(&mut self) -> Option<Addressee> {
        let hub = crate::data::database();
        let connector = Actor::Connector { name: processes::CONNECTOR.into() };
        let thread = self.bot.thread.clone();
        let found = hub.read(|read| processes::of_thread(read, &thread)).unwrap().pop().unwrap();
        let end = ProcessAction::Exited { id: found.id.clone(), run: 1, code: Some(0), signal: None, tail: Vec::new() };
        hub.apply(&connector, &end).unwrap();
        let answers = found.wake.as_ref().unwrap().answers;
        let text = process_tools::ended(&found, &["passed".to_owned()]);
        let origin = answers.map_or(Origin::Command, Origin::from);
        self.update(|runner, cx| runner.deliver(text, origin, cx));
        hub.apply(&Actor::App, &ProcessAction::Told { id: found.id, run: 1 }).unwrap();
        answers
    }
}

#[test]
fn a_reply_is_answered_under_the_post_and_the_chat_has_one_closed_row() {
    let mut bench = Bench::new("Reply one");
    let post = bench.post("Mail today");
    bench.reply(post, "When are they due?");
    assert_eq!(Bench::states(post), [ReplyState::Taken]);
    bench.rest();
    assert_eq!(Bench::said(post), ["you: When are they due?", "bot: OK: When are they due?"]);
    assert_eq!(Bench::states(post), [ReplyState::Answered]);
    assert_eq!(bench.chat(), [Bench::row(post)]);
    assert!(bench.read(|runner| runner.quiet_end() && runner.last_reply().is_none()));
    let [prompt] = &bench.prompts()[..] else { panic!("one turn") };
    for part in ["your update \"Mail today\"", "Two invoices came.", "reply now:\n\nWhen are they due?", REPLY_NOTE] {
        assert!(prompt.contains(part), "{part}: {prompt}");
    }
    // The next says what was said before it.
    bench.reply(post, "Pay both.");
    bench.rest();
    let prompt = bench.prompts().pop().unwrap();
    assert!(prompt.contains("You, before:\n\nOK: When are they due?") && prompt.contains("reply now:\n\nPay both."));
    assert_eq!(bench.chat(), [Bench::row(post)], "one conversation is one row while nothing comes between");
}

#[test]
fn a_reply_while_the_bot_works_waits_for_its_turn_and_leaves_the_chats_answer_alone() {
    let mut bench = Bench::new("Reply busy");
    let post = bench.post("Mail today");
    bench.write("on go tell me the colour");
    bench.until("the turn", |bench| bench.read(ThreadRunner::is_busy));
    bench.reply(post, "When are they due?");
    assert!(bench.read(|runner| runner.delivery.pending().count() == 1 && runner.queued().is_empty()));
    // The app is killed meanwhile: the reply still goes once.
    bench.restart();
    bench.go(true);
    bench.rest();
    assert_eq!(Bench::said(post), ["you: When are they due?", "bot: OK: When are they due?"]);
    assert_eq!(bench.prompts().iter().filter(|prompt| prompt.contains("due?")).count(), 1);
    let chat = bench.chat();
    assert_eq!(chat.last(), Some(&Bench::row(post)));
    assert!(went_on(&chat[chat.len() - 2]), "{chat:?}");
}

#[test]
fn a_chat_message_during_a_reply_is_answered_in_the_chat_and_the_reply_after_it() {
    let mut bench = Bench::new("Reply steered");
    let post = bench.post("Mail today");
    bench.reply(post, "narrate the invoices");
    bench.until("its work", |bench| bench.chat().len() == 1 && bench.read(|runner| runner.transcript.items.len() > 2));
    bench.write("And the weather?");
    bench.rest();
    let chat = bench.chat();
    let asked = chat.iter().position(|line| line == "> And the weather?").expect("the user's message");
    assert_eq!(chat[0], Bench::row(post));
    assert!(chat[asked + 1..].iter().any(|line| line.contains("Noted: And the weather?")), "{chat:?}");
    assert_eq!(chat.last(), Some(&Bench::row(post)));
    // It was asked for the reply's answer once, in a turn of its own.
    assert_eq!(Bench::said(post), ["you: narrate the invoices", "bot: Here it is after all."]);
    assert_eq!(bench.prompts().iter().filter(|prompt| prompt.starts_with(UNANSWERED)).count(), 1);
}

#[test]
fn an_answer_given_before_a_chat_message_came_isnt_asked_for_again() {
    let mut bench = Bench::new("Reply answered first");
    let post = bench.post("Mail today");
    // It answers, and then takes in what was sent meanwhile.
    bench.reply(post, "take");
    bench.until("its words", |bench| bench.read(|runner| runner.transcript.items.len() > 1));
    bench.write("And the weather?");
    bench.rest();
    assert_eq!(Bench::said(post), ["you: take", "bot: Working on it"]);
    assert_eq!(bench.chat(), [Bench::row(post), "> And the weather?".into(), "Took: And the weather?".into()]);
    assert_eq!(bench.prompts().len(), 1);
}

#[test]
fn what_a_command_comes_to_is_answered_where_its_turn_was() {
    let mut bench = Bench::new("Reply command");
    let post = bench.post("Mail today");
    bench.reply(post, "background job, then check");
    bench.rest();
    assert_eq!(Bench::said(post)[1..], ["bot: Started the job."]);
    // The chat goes on meanwhile.
    bench.write("hello");
    bench.rest();
    assert_eq!(bench.command_ends(), Some(Addressee::Inbox { post: post.0, reply: 1 }));
    bench.rest();
    assert_eq!(Bench::said(post)[1..], ["bot: Started the job.", "bot: The job passed."]);
    assert_eq!(bench.chat(), [Bench::row(post), "> hello".into(), "OK: hello".into(), Bench::row(post)]);
    // One left running for the chat is told of there.
    bench.write("background job, then check");
    bench.rest();
    assert_eq!(bench.command_ends(), None);
    bench.rest();
    assert_eq!(bench.chat().last().unwrap(), "The job passed.");
    assert_eq!(Bench::said(post).len(), 3);
}

#[test]
fn a_restart_during_a_reply_goes_on_with_it_and_answers_once() {
    let mut bench = Bench::new("Reply restart");
    let post = bench.post("Mail today");
    bench.reply(post, "busy until stopped");
    bench.until("its work", |bench| bench.read(|runner| runner.transcript.items.len() > 1));
    bench.restart();
    bench.rest();
    let said = Bench::said(post);
    assert!(said.len() == 2 && went_on(&said[1]), "{said:?}");
    assert_eq!(bench.chat(), [Bench::row(post)]);
    // Told as it ended, a crash right after doesn't bring the turn back.
    let stored = crate::data::database().read(|read| read.get::<thread_data::StoredThread>(&bench.bot.thread)).unwrap();
    assert!(stored.is_none_or(|stored| stored.meta.state == ThreadState::Idle));
}

#[test]
fn a_reply_a_usage_limit_refused_is_answered_there_once_its_gone() {
    let mut bench = Bench::new("Reply limit");
    let post = bench.post("Mail today");
    bench.reply(post, "hit the limit");
    bench.until("the pause", |bench| bench.read(|runner| runner.pause().is_some() && !runner.is_busy()));
    assert_eq!(Bench::states(post), [ReplyState::Taken]);
    // Another comes meanwhile, and waits.
    let other = bench.post("Hours");
    bench.reply(other, "And Friday?");
    assert!(bench.read(|runner| runner.pause().is_some() && !runner.is_busy()));
    bench.update(|runner, cx| {
        let pause = runner.pause.as_mut().unwrap();
        pause.since -= 4 * 3600;
        pause.until = Some(now() - 60);
        runner.check_pause(cx);
    });
    bench.rest();
    assert_eq!(Bench::said(post), ["you: hit the limit", "bot: Back at it."]);
    assert_eq!(Bench::said(other), ["you: And Friday?", "bot: OK: And Friday?"]);
    assert_eq!(bench.chat(), [Bench::row(post), Bench::row(other)]);
    assert!(!bench.read(|runner| runner.answer_owed));
}

#[test]
fn two_replies_in_two_conversations_are_answered_each_in_its_own() {
    let mut bench = Bench::new("Reply two");
    let (mail, hours) = (bench.post("Mail today"), bench.post("Hours"));
    bench.reply(mail, "on go pay them");
    bench.reply(hours, "Move Friday");
    bench.until("the turn", |bench| bench.read(ThreadRunner::is_busy));
    assert_eq!((Bench::said(mail).len(), Bench::said(hours).len()), (1, 1));
    bench.go(true);
    bench.rest();
    assert_eq!(Bench::said(mail), ["you: on go pay them", "bot: OK: pay them"]);
    assert_eq!(Bench::said(hours), ["you: Move Friday", "bot: OK: Move Friday"]);
}

#[test]
fn a_reply_that_needs_no_answer_or_gets_none_settles() {
    let mut bench = Bench::new("Reply none");
    let post = bench.post("Mail today");
    bench.reply(post, "Thanks!");
    bench.rest();
    assert_eq!((Bench::said(post).len(), Bench::states(post)), (1, vec![ReplyState::NotNeeded]));
    // Nothing at all is asked about, once.
    bench.reply(post, "wordless");
    bench.rest();
    assert_eq!(Bench::said(post)[1..], ["you: wordless", "bot: Here it is after all."]);
    bench.reply(post, "wordless always");
    bench.rest();
    assert_eq!(Bench::states(post)[2], ReplyState::Unanswered);
    let asked = bench.prompts().iter().filter(|prompt| prompt.starts_with(UNANSWERED)).count();
    assert_eq!(asked, 2);
    assert_eq!(bench.chat(), [Bench::row(post)]);
}

#[test]
fn a_stopped_reply_waits_for_nothing_and_a_paused_one_goes_on() {
    let mut bench = Bench::new("Reply stopped");
    let post = bench.post("Mail today");
    bench.reply(post, "busy until stopped");
    bench.until("its work", |bench| bench.read(|runner| runner.transcript.items.len() > 1));
    bench.update(ThreadRunner::stop);
    bench.until("the stop", |bench| !bench.read(ThreadRunner::is_busy));
    assert_eq!(Bench::states(post), [ReplyState::Stopped]);
    // The next one isn't held by that.
    bench.reply(post, "busy until stopped");
    bench.until("its work", |bench| bench.read(|runner| runner.is_busy() && runner.answering.is_some()));
    bench.until("its words", |bench| {
        bench.read(|runner| matches!(runner.transcript.items.last(), Some(Item::Agent { .. })))
    });
    let by = PausedBy { name: "Hubie".into(), reason: None, operator: false };
    bench.update(|runner, cx| runner.pause_for(by, None, cx));
    bench.until("the pause", |bench| !bench.read(ThreadRunner::is_busy));
    assert_eq!(Bench::states(post)[1], ReplyState::Taken);
    bench.update(|runner, cx| assert!(runner.resume_pause(cx)));
    bench.rest();
    assert_eq!(Bench::states(post)[1], ReplyState::Answered);
}

#[test]
fn an_automations_last_words_are_an_update_unless_the_bot_sent_something_itself() {
    let mut bench = Bench::new("Reporter");
    let number = bench.automation("Hours this week");
    bench.run_automation(number, "Hours this week", "Count them");
    bench.rest();
    let [(title, text)] = &bench.sent()[..] else { panic!("one update: {:?}", bench.sent()) };
    assert_eq!((title.as_str(), text.starts_with("OK: Automation a")), ("Hours this week", true));
    assert!(bench.prompts()[0].contains("as an update titled \"Hours this week\""));
    assert!(bench.read(ThreadRunner::quiet_end));
    let report = crate::data::database().read(bot_posts::last).unwrap();
    assert!(bench.chat()[0].starts_with("Report("), "{:?} {report}", bench.chat());

    // With nothing for them, nothing is sent.
    bench.run_automation(number, "Hours this week", "mute");
    bench.rest();
    assert_eq!(bench.sent().len(), 1);

    // Sent by itself during the turn, its last words stay where they were.
    bench.run_automation(number, "Hours this week", "on go count them");
    bench.until("the turn", |bench| bench.read(ThreadRunner::is_busy));
    bench.post("Hours, by day");
    bench.go(true);
    bench.rest();
    assert_eq!(
        bench.sent().iter().map(|(title, _)| title.as_str()).collect::<Vec<_>>(),
        ["Hours this week", "Hours, by day"]
    );
    assert!(bench.chat().last().unwrap().starts_with("OK: "));
    assert!(bench.read(ThreadRunner::quiet_end), "no second entry for it");
}

#[test]
fn an_automations_report_survives_a_restart_a_command_and_a_chat_message() {
    let mut bench = Bench::new("Steady reporter");
    let number = bench.automation("Build");
    bench.run_automation(number, "Build", "on go look");
    bench.until("the turn", |bench| bench.read(ThreadRunner::is_busy));
    bench.restart();
    bench.rest();
    assert!(went_on(&bench.sent()[0].1), "{:?}", bench.sent());

    // The report is what the command comes to, not that it started.
    bench.run_automation(number, "Build", "background job, then check");
    bench.rest();
    assert_eq!(bench.sent().len(), 1);
    assert!(matches!(bench.command_ends(), Some(Addressee::Automation { .. })));
    bench.rest();
    assert_eq!(bench.sent()[1], ("Build".into(), "The job passed.".into()));

    // The user's message takes the turn to the chat, and the report is asked for after it.
    bench.run_automation(number, "Build", "narrate it");
    bench.until("its work", |bench| bench.read(|runner| runner.commands_for().is_empty() && runner.is_busy()));
    bench.write("And the weather?");
    bench.rest();
    assert!(bench.chat().iter().any(|line| line.contains("Noted: And the weather?")));
    assert_eq!(bench.sent().len(), 3);
    assert!(bench.sent()[2].1.contains("The user wrote in your chat while you worked"), "{:?}", bench.sent());
}

#[test]
fn work_the_agent_goes_on_with_by_itself_is_for_whom_it_was_started() {
    let mut bench = Bench::new("Reply by itself");
    let post = bench.post("Mail today");
    bench.reply(post, "hello");
    bench.rest();
    // As Claude Code does with what it left running.
    bench.update(|runner, _| runner.background_for = Some(Addressee::Inbox { post: post.0, reply: 1 }));
    bench.update(|runner, cx| {
        runner.on_event(Event::TextDelta("It ended.".into()), cx);
        runner.on_event(Event::TurnFinished { error: None }, cx);
    });
    assert_eq!(Bench::said(post)[2..], ["bot: It ended."]);
    assert_eq!(bench.chat(), [Bench::row(post)]);
}

#[test]
fn what_cant_be_stored_shows_in_the_chat() {
    let mut bench = Bench::new("Reply gone");
    bench.update(|runner, cx| {
        let steps =
            runner.delivery.deliver(message("hello", Origin::InboxReply { post: 9_999_999, reply: 1, folded: None }));
        runner.run(steps, cx);
    });
    bench.rest();
    assert_eq!(bench.chat()[1..], ["OK: hello"]);
    assert!(!bench.read(ThreadRunner::quiet_end));
}

#[test]
fn the_answer_to_a_question_asked_for_a_reply_is_for_the_reply() {
    let mut bench = Bench::new("Reply asks");
    let post = bench.post("Mail today");
    bench.reply(post, "on go mute");
    bench.until("the turn", |bench| bench.read(ThreadRunner::is_busy));
    let question = ar_agents::Question {
        question: "Which colour?".into(),
        header: String::new(),
        options: vec![ar_agents::Choice { label: "Blue".into(), description: String::new() }],
        multiple: false,
    };
    bench.update(|runner, cx| runner.ask_user(vec![question], cx)).unwrap();
    bench.go(true);
    bench.rest();
    assert_eq!(Bench::states(post), [ReplyState::Taken], "it waits for the user's answer");
    let at = bench.read(|runner| runner.transcript.posted().next().unwrap().0);
    let answer = PromptAnswer::Answers(vec![ar_agents::Answer::picked(["Blue"])]);
    bench.update(|runner, cx| runner.answer_prompt(at, &answer, cx));
    bench.rest();
    assert_eq!(Bench::states(post), [ReplyState::Answered]);
    assert!(Bench::said(post)[1].contains("Blue"), "{:?}", Bench::said(post));
}

#[test]
fn a_chat_message_during_a_notices_turn_has_the_rest_answer_it() {
    use ar_agents::transcript::Answers;
    let mut bench = Bench::new("Notice steered");
    bench.update(|runner, cx| runner.deliver("narrate the news".into(), Origin::Task, cx));
    bench.until("its work", |bench| bench.read(|runner| runner.transcript.items.len() > 2));
    bench.write("And the weather?");
    bench.rest();
    assert!(!bench.read(ThreadRunner::quiet_end), "its answer is news");
    bench.read(|runner| {
        let (items, turns) = (&runner.transcript.items, runner.transcript.turns());
        let asked = items.iter().position(|item| matches!(item, Item::User { origin: Origin::User, .. })).unwrap();
        assert!((0..asked).all(|at| turns.at(at) == Answers::Nobody));
        assert!((asked..items.len()).all(|at| turns.at(at) == Answers::Chat));
    });
    // The next notice's turn is nobody's again.
    bench.update(|runner, cx| runner.deliver("news".into(), Origin::Task, cx));
    bench.rest();
    assert!(bench.read(ThreadRunner::quiet_end));
}

#[test]
fn what_a_command_comes_to_is_news_only_when_the_user_had_it_run() {
    let mut bench = Bench::new("Command news");
    for (origin, quiet) in [(Origin::Task, true), (Origin::User, false)] {
        if origin == Origin::User {
            bench.write("background job, then check");
        } else {
            bench.update(|runner, cx| runner.deliver("background job, then check".into(), origin, cx));
        }
        bench.rest();
        bench.restart();
        assert_eq!(bench.command_ends(), None);
        bench.rest();
        assert_eq!(bench.chat().last().unwrap(), "The job passed.");
        assert_eq!(bench.read(ThreadRunner::quiet_end), quiet, "{origin:?}");
    }
}

#[test]
fn a_report_that_goes_nowhere_shows_in_the_chat() {
    use ar_agents::transcript::Answers;
    let mut bench = Bench::new("Lost reporter");
    let number = bench.automation("Hours");
    // Its bot is gone from the store, so the inbox takes nothing from it.
    bench.run_automation(number, "Hours", "on go count them");
    bench.until("the turn", |bench| bench.read(ThreadRunner::is_busy));
    bench.update(|runner, _| runner.bot.as_mut().unwrap().id = "nobody".into());
    bench.go(true);
    bench.rest();
    assert!(!bench.read(ThreadRunner::quiet_end));
    assert_eq!(bench.read(|runner| runner.transcript.turns().last()), Answers::Chat);
}

#[test]
fn the_answer_to_a_request_is_the_users_message_and_its_turn_the_chats() {
    let (mut bench, post) = Bench::asking("Request one", "Which color?");
    bench.answer(post, "Blue");
    bench.rest();
    let asked = "Answer to your request \"Which color?\":\n\nBlue";
    let replied = "OK: Answer to your request \"Which color?\": Blue";
    assert_eq!(bench.chat(), [format!("> {asked}"), replied.into()]);
    assert_eq!((Bench::states(post), Bench::said(post).len()), (vec![ReplyState::Answered], 1));
    assert!(bench.read(|runner| !runner.quiet_end() && runner.answering().is_none()));
    assert_eq!(bench.prompts(), [asked], "with no word on where its answer goes");
}

#[test]
fn an_answer_while_the_agent_works_goes_once_also_over_a_restart() {
    let (mut bench, post) = Bench::asking("Request busy", "Which door?");
    bench.write("on go paint it");
    bench.until("the turn", |bench| bench.read(ThreadRunner::is_busy));
    // What the user wrote ended that request; the agent asks again.
    assert_eq!(Bench::stored(post).over, Some(RequestOver::InChat));
    let post = bench.request("Which door?");
    bench.answer(post, "The left");
    assert_eq!(bench.read(|runner| runner.queued().len()), 1);
    bench.restart();
    bench.go(true);
    bench.rest();
    assert_eq!(bench.heard("Which door?"), 1, "{:?}", bench.prompts());
    assert_eq!(bench.chat().iter().filter(|line| line.starts_with("> Answer to your request")).count(), 1);
}

#[test]
fn an_answer_has_a_stopped_a_failed_and_a_done_chat_go_on_and_a_pause_holds_it() {
    let (mut bench, _) = Bench::asking("Request held", "Which wall?");
    bench.write("busy until stopped");
    bench.until("its work", |bench| bench.read(|runner| runner.transcript.items.len() > 1));
    let post = bench.request("Which wall?");
    bench.update(ThreadRunner::stop);
    bench.until("the stop", |bench| !bench.read(ThreadRunner::is_busy));
    assert!(Bench::stored(post).is_open(), "stopping its turn answers nothing");
    bench.answer(post, "North");
    bench.rest();
    assert_eq!(bench.heard("Which wall?"), 1);

    bench.write("fail now");
    bench.until("the failure", |bench| bench.read(|runner| runner.state() == ThreadState::Failed));
    let post = bench.request("Which roof?");
    bench.answer(post, "Flat");
    bench.rest();
    assert_eq!(bench.heard("Which roof?"), 1);

    // Marked done, a request is over; one answered just before still arrives, and reopens the chat.
    let post = bench.request("Which gate?");
    bench.update(ThreadRunner::mark_done);
    assert_eq!(Bench::stored(post).over, Some(RequestOver::InChat));
    let post = bench.request("Which fence?");
    Bench::write_answer(post, "Low");
    bench.update(ThreadRunner::mark_done);
    assert!(Bench::stored(post).over.is_none());
    bench.pass_on(post);
    assert!(!bench.read(ThreadRunner::is_done));
    bench.rest();
    assert_eq!(bench.heard("Which fence?"), 1);

    let post = bench.request("Which path?");
    bench.write("busy until stopped");
    bench.until("its work", |bench| bench.read(ThreadRunner::is_busy));
    assert_eq!(Bench::stored(post).over, Some(RequestOver::InChat));
    let post = bench.request("Which path?");
    let by = PausedBy { name: "You".into(), reason: None, operator: true };
    bench.update(|runner, cx| runner.pause_for(by, None, cx));
    bench.until("the pause", |bench| !bench.read(ThreadRunner::is_busy));
    bench.answer(post, "Gravel");
    bench.cx.run_until_parked();
    assert!(bench.read(|runner| runner.pause().is_some() && !runner.is_busy() && runner.queued().len() == 1));
    assert_eq!(bench.heard("Which path?"), 0);
    bench.update(|runner, cx| assert!(runner.resume_pause(cx)));
    bench.until("the answer", |bench| bench.heard("Which path?") == 1);
}
