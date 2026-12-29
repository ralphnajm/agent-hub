//! Whether a bot works, in one answer for everything that shows it: its row in Conversations, the
//! card of a link to its chat and the pill above its message box.

use gpui::App;

use super::work_state::{Standing, WorkState};
use super::workspace::WorkspaceView;
use ar_store::bots::Bot;

/// What of a bot's works now. What waits, on anyone or a usage limit, isn't in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct BotWork {
    /// Its own chat: a turn runs, or a command in the background.
    chat: bool,
    /// How many of its agents.
    agents: usize,
}

impl BotWork {
    /// The bot whose chat is at `chat`, with a turn not over yet if `busy`, and whose agents are
    /// at `agents`.
    fn of<'a>(chat: &WorkState, busy: bool, agents: impl IntoIterator<Item = &'a WorkState>) -> Self {
        let works = |state: &WorkState| state.standing() == Standing::Running;
        // A turn being stopped, or handing over to a fresh session, still shows in the chat.
        let ending = busy && !matches!(chat, WorkState::OnYou | WorkState::OnBot(_));
        Self { chat: works(chat) || ending, agents: agents.into_iter().filter(|state| works(state)).count() }
    }

    #[cfg(test)]
    pub(super) fn new(chat: bool, agents: usize) -> Self {
        Self { chat, agents }
    }

    /// What works: "Working", "2 agents working", or both; none when nothing does.
    pub(super) fn label(self) -> Option<String> {
        let agents = (self.agents > 0).then(|| agents_working(self.agents));
        match (self.chat, agents) {
            (true, Some(agents)) => Some(format!("Working · {agents}")),
            (true, None) => Some("Working".to_owned()),
            (false, agents) => agents,
        }
    }
}

/// How many agents work, as a bot's row and its pill both say it.
pub(super) fn agents_working(count: usize) -> String {
    if count == 1 { "1 agent working".to_owned() } else { format!("{count} agents working") }
}

impl WorkspaceView {
    /// Whether `bot` works, and what of it: its own turn, its command in the background, its agents.
    pub(super) fn bot_work(&self, bot: &Bot, cx: &App) -> BotWork {
        let busy = self.runners.get(&bot.thread).is_some_and(|runner| runner.read(cx).is_busy());
        let agents = self.bot_sessions(&bot.id, cx);
        BotWork::of(&self.bot_chat_state(bot, cx), busy, agents.iter().map(|(_, state)| state))
    }

    /// What `bot` is at in its own chat.
    pub(super) fn bot_chat_state(&self, bot: &Bot, cx: &App) -> WorkState {
        match self.runners.get(&bot.thread) {
            Some(runner) => Self::loaded_work_state(runner.read(cx), cx),
            None => self
                .workspace
                .thread(&self.bot_store.home(&bot.id), &bot.thread)
                .map_or(WorkState::Idle, |meta| self.saved_work_state(meta, cx)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_orbs::OrbState;

    const TURN: WorkState = WorkState::Working(OrbState::Working, "Working");

    fn label(chat: &WorkState, busy: bool, agents: &[WorkState]) -> Option<String> {
        BotWork::of(chat, busy, agents).label()
    }

    #[test]
    fn a_bot_works_while_its_turn_its_command_or_any_of_its_agents_does() {
        for chat in [TURN, WorkState::Background, WorkState::Retrying] {
            assert_eq!(label(&chat, false, &[]).as_deref(), Some("Working"), "{chat:?}");
            assert_eq!(label(&chat, true, &[TURN]).as_deref(), Some("Working · 1 agent working"), "{chat:?}");
        }
        for chat in [WorkState::Idle, WorkState::Paused(None), WorkState::OnYou, WorkState::Failed] {
            let agents = [WorkState::Background, WorkState::Retrying, TURN];
            assert_eq!(label(&chat, false, &agents).as_deref(), Some("3 agents working"), "{chat:?}");
            assert_eq!(label(&chat, false, &[]), None, "{chat:?}");
        }
    }

    #[test]
    fn what_waits_doesnt_work() {
        let waiting = [WorkState::OnBot("Hubie".into()), WorkState::OnYou, WorkState::Paused(None)];
        assert_eq!(label(&WorkState::Idle, false, &waiting), None);
        let one = [&waiting[..], &[TURN]].concat();
        assert_eq!(label(&WorkState::Idle, false, &one).as_deref(), Some("1 agent working"));
        // Its own turn, while it asks the user.
        assert_eq!(label(&WorkState::OnYou, true, &[]), None);
    }

    #[test]
    fn a_turn_not_over_yet_counts_as_the_chat_shows_it() {
        for chat in [WorkState::Idle, WorkState::Paused(None)] {
            assert_eq!(label(&chat, true, &[]).as_deref(), Some("Working"), "{chat:?}");
        }
    }
}
