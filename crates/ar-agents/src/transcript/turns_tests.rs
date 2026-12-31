use super::*;
use crate::prompts::{ANSWERED, CARRY_ON_MESSAGE, LIMIT_CONTINUE_MESSAGE, RESTART_MESSAGE, UNANSWERED_MESSAGE};
use crate::transcript::{Asked, NO_REPLY, Transcript};
use crate::{Event, ToolCall};

const CHAT: Answers = Answers::Chat;
const NOBODY: Answers = Answers::Nobody;

/// A bot's conversation, as its runner writes it.
#[derive(Default)]
struct Chat(Transcript, usize);

impl Chat {
    /// `text` starts a turn, or goes into the one that runs.
    fn told(&mut self, text: &str, origin: Origin) -> &mut Self {
        let push = if self.0.busy { Transcript::push_steered } else { Transcript::push_user };
        push(&mut self.0, text.into(), vec![], vec![], origin, vec![]);
        self
    }

    fn says(&mut self, text: &str) -> &mut Self {
        self.0.apply(Event::TextStarted);
        self.0.apply(Event::TextDelta(text.into()));
        self
    }

    fn calls(&mut self, input: &str, output: &str) -> &mut Self {
        self.1 += 1;
        let id = self.1.to_string();
        self.0.apply(Event::ToolCall(ToolCall {
            id: id.clone(),
            name: "bash".into(),
            label: "bash".into(),
            server: None,
            kind: ToolKind::Run,
            summary: String::new(),
            input: input.into(),
        }));
        self.0.apply(Event::ToolResult { id, output: output.into(), is_error: false });
        self
    }

    fn ends(&mut self) -> &mut Self {
        // What agents say of where their conversation can go back to.
        self.0.apply(Event::Checkpoint { id: "c".into() });
        self.0.apply(Event::TurnFinished { error: None });
        self
    }

    fn fails(&mut self) -> &mut Self {
        self.0.apply(Event::TurnFinished { error: Some("Limit".into()) });
        self
    }

    fn fresh(&mut self) -> &mut Self {
        self.0.items.push(Item::FreshSession { bot: "Ada".into(), handoff: None, at: None, continued: None });
        self
    }

    /// A whole turn.
    fn turn(&mut self, text: &str, origin: Origin, reply: &str) -> &mut Self {
        self.told(text, origin).says(reply).ends()
    }

    /// Whom each of the agent's words answer, the same whether read while the last turn runs or after a restart.
    fn answers(&self) -> Vec<(&str, Answers)> {
        let turns = self.0.turns();
        let restored = Turns::of(&self.0.items, None);
        let mut said = Vec::new();
        for (at, item) in self.0.items.iter().enumerate() {
            if let Item::Agent { text, .. } = item {
                assert_eq!(turns.at(at), restored.at(at), "{text}");
                said.push((text.as_str(), turns.at(at)));
            }
        }
        said
    }

    fn last(&self) -> Answers {
        self.answers().last().unwrap().1
    }
}

fn answered() -> Chat {
    let mut chat = Chat::default();
    chat.turn("hi", Origin::User, "hello");
    chat
}

#[test]
fn only_the_users_turns_answer_the_chat() {
    let mut chat = answered();
    let hours = Addressee::Automation { automation: 1, after: None };
    for origin in [Origin::Task, Origin::Worker, Origin::Thread, Origin::App, Origin::ReviewRound] {
        chat.turn("news", origin, "noted");
        assert_eq!(chat.last(), NOBODY, "{origin:?}");
        assert!(!chat.0.turns().owes_answer());
    }
    chat.turn("Count", hours.into(), "38 hours");
    assert_eq!(chat.last(), Answers::Inbox(hours));
    // A notice after it has a turn of its own, also when the one before said nothing.
    chat.told("news", Origin::Task).calls("", "").ends();
    chat.turn("news", Origin::Task, "noted");
    assert_eq!(chat.last(), NOBODY);
    chat.turn("ok?", Origin::User, "yes").fresh().says("going on").ends();
    assert_eq!(chat.answers()[7..], [("noted", NOBODY), ("yes", CHAT), ("going on", NOBODY)]);
}

#[test]
fn the_users_message_in_a_notices_turn_has_the_rest_answer_them() {
    let mut chat = answered();
    chat.told("news", Origin::Task).says("looking").calls("", "");
    chat.told("and mine?", Origin::User).says("yours is fine");
    assert!(chat.0.turns().owes_answer() && chat.0.turns().answered_operator());
    chat.ends();
    assert_eq!(chat.answers()[1..], [("looking", NOBODY), ("yours is fine", CHAT)]);
    assert!(!chat.0.turns().owes_answer());
    // A notice that comes into the user's turn leaves it theirs.
    chat.told("does it pass?", Origin::User).says("running it").told("news", Origin::Task).says("it passes").ends();
    assert_eq!(chat.last(), CHAT);
}

#[test]
fn what_goes_on_with_a_turn_answers_the_same() {
    for text in [LIMIT_CONTINUE_MESSAGE, CARRY_ON_MESSAGE, RESTART_MESSAGE] {
        let mut chat = answered();
        chat.told("news", Origin::Task).says("looking").fails().turn(text, Origin::App, "done");
        assert_eq!(chat.last(), NOBODY, "{text}");
        chat.told("build it", Origin::User).says("on it").fails().turn(text, Origin::App, "built");
        assert_eq!(chat.last(), CHAT, "{text}");
        assert!(!chat.0.turns().owes_answer());
    }
    // Cut short, what the user asked is still owed, by whichever turn comes next.
    let mut chat = answered();
    chat.told("build it", Origin::User).fails();
    assert!(chat.0.turns().owes_answer());
    chat.turn("news", Origin::Task, "built, and noted").turn("news", Origin::Task, "noted");
    assert_eq!(chat.answers()[1..], [("built, and noted", CHAT), ("noted", NOBODY)]);
    // Not what they stopped.
    chat.told("build it", Origin::User).0.stopped();
    chat.turn("news", Origin::Task, "noted");
    assert_eq!(chat.last(), NOBODY);
    // A handoff goes on with what was cut short.
    chat.told("build it", Origin::User).says("on it").fails().fresh().says("built").ends();
    assert_eq!(chat.last(), CHAT);
}

#[test]
fn a_message_without_an_answer_is_owed_one() {
    let mut chat = answered();
    chat.turn("and?", Origin::User, NO_REPLY);
    assert!(chat.0.turns().owes_answer() && !chat.0.turns().answered_operator());
    chat.turn(UNANSWERED_MESSAGE, Origin::App, "this");
    assert_eq!(chat.last(), CHAT);
    assert!(!chat.0.turns().owes_answer());
    // A slash command is carried out without a word.
    chat.told("/compact", Origin::User).ends();
    chat.turn("news", Origin::Task, "noted");
    assert_eq!(chat.last(), NOBODY);
    // The answer to what it asked the user is theirs too.
    chat.turn(&format!("{ANSWERED}\n- Which?"), Origin::App, "blue then");
    assert_eq!(chat.last(), CHAT);
}

#[test]
fn what_a_command_comes_to_is_for_whom_its_turn_answered() {
    let background = "Running in the background as p1. You're told when it ends, so there's no need to wait.";
    let handed = "half\n\n[Still running after 10s, as p2: so you stay reachable. Its result comes later.]";
    let ended = |id: u32| format!("Your command p{id} ended: Exited (0), after 9s.\n\n```\nmake\n```");
    for output in [background, handed] {
        let id = if output == background { 1 } else { 2 };
        let mut chat = answered();
        chat.told("news", Origin::Task).calls("{}", output).says("started").ends();
        chat.turn(&ended(id), Origin::Command, "it passed");
        assert_eq!(chat.last(), NOBODY);
        chat.told("run it", Origin::User).calls("{}", output).says("started").ends();
        // Whatever comes between.
        chat.turn("news", Origin::Task, "noted").turn(&ended(id), Origin::Command, "it passed");
        assert_eq!(chat.last(), CHAT);
        // The user may ask after one that a notice's turn left.
        chat.told("news", Origin::Task).calls("{}", output).says("started").ends();
        chat.turn("how is it?", Origin::User, "running").turn(&ended(id), Origin::Command, "it passed");
        assert_eq!(chat.last(), CHAT);
    }
    // Several at once, one of them the user's; and one from before what's at hand.
    let mut chat = answered();
    chat.told("run it", Origin::User).calls("{}", background).says("started").ends();
    chat.told("news", Origin::Task).calls("{}", handed).says("started").ends();
    chat.turn(&format!("{}\n\n{}", ended(2), ended(1)), Origin::Command, "both passed");
    assert_eq!(chat.last(), CHAT);
    chat.turn("news", Origin::Task, "noted").turn(&ended(9), Origin::Command, "it passed");
    assert_eq!(chat.last(), CHAT);
}

#[test]
fn work_the_agent_takes_up_by_itself_is_for_whom_it_was_left() {
    let left = r#"{"command":"make","run_in_background":true}"#;
    let mut chat = answered();
    chat.told("news", Origin::Task).calls(left, "Started").says("started").ends();
    chat.says("it passed").ends();
    assert_eq!(chat.last(), NOBODY);
    chat.told("run it", Origin::User).calls(left, "Started").says("started").ends();
    chat.turn("news", Origin::Task, "noted").says("it passed").ends();
    assert_eq!(chat.last(), CHAT);
    // Which of two ended isn't known: what could be the user's shows.
    chat.told("run it", Origin::User).calls(left, "Started").says("started").ends();
    chat.told("news", Origin::Task).calls(left, "Started").says("started").ends();
    chat.says("one passed").ends().says("both passed").ends();
    assert_eq!(chat.answers().iter().rev().take(2).map(|said| said.1).collect::<Vec<_>>(), [CHAT, CHAT]);
}

#[test]
fn an_answered_question_has_the_rest_of_its_turn_answer_the_user() {
    let mut chat = answered();
    chat.told("news", Origin::Task).says("looking").calls("", "");
    if let Some(Item::Tool(tool)) = chat.0.items.last_mut() {
        tool.asked = Some(Asked { questions: vec![], answers: Some(vec![]) });
    }
    chat.says("blue it is").ends();
    assert_eq!(chat.answers()[1..], [("looking", NOBODY), ("blue it is", CHAT)]);
}

#[test]
fn a_report_that_couldnt_be_sent_shows() {
    let mut chat = answered();
    let hours = Addressee::Automation { automation: 1, after: None };
    chat.told("Count", hours.into()).says("counting").calls("", "").says("38 hours");
    assert_eq!(chat.0.settle_unsent(), Some(2));
    chat.ends();
    assert_eq!(chat.answers()[1..], [("counting", Answers::Inbox(hours)), ("38 hours", CHAT)]);
}

#[test]
fn a_session_that_makes_room_in_a_turn_goes_on_with_it() {
    let hours = Addressee::Inbox { post: 3, reply: 1 };
    let mut chat = answered();
    chat.told("When?", hours.into()).fresh().says("Friday");
    let turns = chat.0.turns();
    assert_eq!((0..5).filter(|&at| turns.starts_at(at)).collect::<Vec<_>>(), [0, 2]);
    // Read with what came before, only what reads differently has changed.
    let later = Turns::of(&chat.0.items[1..], None);
    assert_eq!((turns.changed_since(&later, 1, 5), turns.changed_since(&turns, 0, 5)), (Some(1), None));
    assert_eq!(chat.last(), Answers::Inbox(hours));
}

#[test]
fn conversations_from_before_turns_ends_were_kept_fold_too() {
    let mut chat = answered();
    chat.turn("news", Origin::Task, "noted").turn("news", Origin::App, "noted too").turn("ok?", Origin::User, "yes");
    for item in &mut chat.0.items {
        match item {
            Item::Agent { ends_turn, .. } => *ends_turn = false,
            Item::User { rewind, .. } => *rewind = None,
            _ => {}
        }
    }
    assert_eq!(chat.answers(), [("hello", CHAT), ("noted", NOBODY), ("noted too", NOBODY), ("yes", CHAT)]);
    // Without the start of the conversation, a turn there isn't known.
    assert_eq!(Turns::of(&chat.0.items[1..], None).at(0), CHAT);
}
