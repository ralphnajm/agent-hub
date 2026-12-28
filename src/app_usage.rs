//! Counts how the app is used ([`ar_data::app_usage`]): [`record`] adds to
//! totals in memory, written every [`WRITE_EVERY`] and at quit, so counting
//! costs no write of its own. A crash loses the last minute.
//!
//! It's called from the few places everything goes through: the workspace as
//! it draws (`ui::commands`, for screens and tabs), its command dispatch (there
//! too), the global search as it closes, and the thread runner, which times
//! the agent's first words with a [`Wait`].

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui::App;

use ar_data::Hub;
use ar_data::app_usage::{Command, Count, How, Tally};

const WRITE_EVERY: Duration = Duration::from_mins(1);

static TALLY: Mutex<Tally> = Mutex::new(Tally::new());

/// Counts one thing that happened, today.
pub fn record(count: Count) {
    TALLY.lock().unwrap_or_else(PoisonError::into_inner).add(crate::clock::today(), count);
}

/// Counts that the user ran `command`, `how`.
pub fn ran(command: Command, how: How) {
    record(Count::Ran(command, how));
}

/// Writes what was counted since the last time. What can't be written waits for the next.
pub fn write(hub: &Hub) {
    let tally = std::mem::take(&mut *TALLY.lock().unwrap_or_else(PoisonError::into_inner));
    if let Err(err) = hub.add_app_usage(&tally) {
        tracing::warn!("Could not save how the app is used: {err}");
        TALLY.lock().unwrap_or_else(PoisonError::into_inner).absorb(tally);
    }
}

/// Writes the counts every [`WRITE_EVERY`] while the app runs, off the UI thread.
pub fn keep_writing(cx: &mut App) {
    let hub = crate::data::hub(cx);
    let executor = cx.background_executor().clone();
    cx.background_executor()
        .spawn(async move {
            loop {
                executor.timer(WRITE_EVERY).await;
                write(&hub);
            }
        })
        .detach();
}

/// How long the user waits for an agent's first words after their message.
/// A message can wait for a running turn first: what that turn goes on
/// saying doesn't answer it.
#[derive(Debug, Default)]
pub struct Wait {
    /// When the oldest message without an answer was sent.
    asked: Option<Instant>,
    /// Whether the agent has it.
    heard: bool,
}

impl Wait {
    /// The user sent a message.
    pub fn ask(&mut self, now: Instant) {
        self.asked.get_or_insert(now);
    }

    /// The agent was given the user's message.
    pub fn hear(&mut self) {
        self.heard = self.asked.is_some();
    }

    /// The agent said something: how long that took, if it answers a message.
    pub fn answer(&mut self, now: Instant) -> Option<Duration> {
        if !std::mem::take(&mut self.heard) {
            return None;
        }
        self.asked.take().map(|asked| now.duration_since(asked))
    }

    /// The turn ended. Without an answer to what it was given, none is timed.
    pub fn turn_ended(&mut self) {
        if self.heard {
            self.forget();
        }
    }

    /// Nobody waits any more.
    pub fn forget(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_runs_from_the_first_message_to_the_first_words_after_the_agent_has_it() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut wait = Wait::default();
        assert_eq!(wait.answer(at(0)), None);
        wait.ask(at(0));
        wait.hear();
        assert_eq!(wait.answer(at(3)), Some(Duration::from_secs(3)));
        // More words of the same answer.
        assert_eq!(wait.answer(at(4)), None);
        // Sent while the turn goes on: its words, and its end, aren't the answer.
        wait.ask(at(5));
        assert_eq!(wait.answer(at(6)), None);
        wait.turn_ended();
        wait.ask(at(7));
        wait.hear();
        assert_eq!(wait.answer(at(9)), Some(Duration::from_secs(4)));
        // A turn that ends without a word times nothing, nor does the next one's first word.
        wait.ask(at(10));
        wait.hear();
        wait.turn_ended();
        wait.hear();
        assert_eq!(wait.answer(at(20)), None);
    }
}
