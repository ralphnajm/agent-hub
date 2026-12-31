//! What the app says to an agent for the user, to keep it going: the
//! conversation shows these as lines rather than messages, and whom such a
//! turn answers goes by them ([`crate::transcript::Turns`]).

use crate::delivery::Origin;

/// A message the app sends for the user to keep the agent going: the
/// conversation shows it as a quiet line rather than a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppPrompt {
    /// The usage limit that paused the thread reset.
    LimitReset,
    /// The app restarted while the agent worked.
    Restarted,
    /// The user carried on with a turn that was cut short.
    CarriedOn,
    /// Someone's pause that cut off a turn was lifted.
    Resumed,
    /// The app tried a turn again after a sign-in error.
    Retried,
    /// A bot ended its turn on the user's message without answering it.
    Unanswered,
}

impl AppPrompt {
    /// Which of the app's prompts `text` is, if the app sent it (not the user typing the same).
    pub fn of(text: &str, origin: Origin) -> Option<Self> {
        // What has a turn go on is for whom the turn was.
        if origin != Origin::App && origin.addressee().is_none() {
            return None;
        }
        match text {
            LEGACY_LIMIT_RESET_MESSAGE | LIMIT_CONTINUE_MESSAGE => Some(Self::LimitReset),
            CARRY_ON_MESSAGE => Some(Self::CarriedOn),
            RESUME_MESSAGE => Some(Self::Resumed),
            RETRY_MESSAGE => Some(Self::Retried),
            UNANSWERED_MESSAGE => Some(Self::Unanswered),
            // With what the agent is to do again, which the conversation doesn't show.
            text if text.starts_with(RESTART_OPENING) => Some(Self::Restarted),
            _ => None,
        }
    }

    /// What the line says happened.
    pub fn label(self) -> &'static str {
        match self {
            Self::LimitReset => "Usage limit reset",
            Self::Restarted => "Agent Hub restarted",
            Self::CarriedOn => "Turn cut short",
            Self::Resumed => "Resumed after a pause",
            Self::Retried => "Tried again after a sign-in error",
            Self::Unanswered => "Asked for an answer",
        }
    }
}

/// What a thread someone paused mid-turn tells its agent as it's resumed.
pub const RESUME_MESSAGE: &str = "Your work was paused before you finished, and has been resumed now. Carry on where you left off, and re-run any \
     command that was cut off.";

/// What a thread whose turn failed on a passing sign-in error tells its agent as the app tries again.
pub const RETRY_MESSAGE: &str = "Your last turn was cut off by a sign-in error. Carry on where you left off.";

/// What a bot is told when its turn on the user's message ends without a reply.
pub const UNANSWERED_MESSAGE: &str = "Your turn ended without a reply to the user's message. They are always answered: reply to it now (thread_read \
     has it, if you don't see it).";

/// How every restart message opens, those sent by earlier versions too.
pub const RESTART_OPENING: &str = "Agent Hub restarted while you were working.";

/// What a thread the app's restart cut short tells its agent.
pub const RESTART_MESSAGE: &str = "Agent Hub restarted while you were working. Carry on from where you left off. A command you had running was probably cut off: check whether it's still running before you run it again.";

/// What a thread cut short tells its agent when the user carries on.
pub const CARRY_ON_MESSAGE: &str = "Your last turn was cut short before it finished. Carry on where you left off.";
/// What a thread the usage limit cut short tells its agent once that reset.
pub const LIMIT_CONTINUE_MESSAGE: &str =
    "Your last turn was cut short before it finished. Your usage limit has reset. Carry on where you left off.";
/// The same, as earlier versions sent it.
pub const LEGACY_LIMIT_RESET_MESSAGE: &str = "Your usage limit has reset. Carry on where you left off.";
/// How the message with the answers to an agent's questions starts.
pub const ANSWERED: &str = "Your questions were answered:";
pub const SKIPPED: &str = "Your questions were skipped, without an answer:";

/// Whether `text`, a message from the app, brings the agent what the user
/// decided on its questions.
pub fn is_answer(text: &str) -> bool {
    text.starts_with(ANSWERED) || text.starts_with(SKIPPED)
}
