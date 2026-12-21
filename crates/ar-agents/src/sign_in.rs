//! The sign-in gate: while an agent's stored sign-in is about to expire,
//! several processes renewing it at once can fail each other's turns. Around
//! the expiry, one start or turn goes through at a time, each waiting until
//! the one before has reached the API (which renews the sign-in under the
//! agent's own lock). Pure logic: the app keeps the clock and the waiting.

/// How long before the expiry the gate closes, in seconds.
pub const WINDOW: i64 = 10 * 60;
/// The longest one waits on the one before it, in seconds: a dead one holds nothing for long.
pub const MAX_WAIT: i64 = 60;

/// What the gate says to something that wants to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admit {
    Go,
    Wait,
}

/// Lets one through at a time inside the window around the expiry.
#[derive(Debug, Default)]
pub struct Gate {
    /// When the one let through last went, while it hasn't reached the API.
    inflight: Option<i64>,
}

impl Gate {
    fn open(now: i64, expiry: Option<i64>) -> bool {
        match expiry {
            None => true,
            Some(expiry) => now < expiry - WINDOW,
        }
    }

    /// Whether the one that went last no longer holds the gate.
    fn free(&self, now: i64) -> bool {
        self.inflight.is_none_or(|since| now - since >= MAX_WAIT)
    }

    /// Asks to go. `expiry` is the stored sign-in's, if known. Outside the
    /// window, everything goes; inside it, one at a time.
    pub fn admit(&mut self, now: i64, expiry: Option<i64>) -> Admit {
        if Self::open(now, expiry) {
            self.inflight = None;
            return Admit::Go;
        }
        if self.free(now) {
            self.inflight = Some(now);
            Admit::Go
        } else {
            Admit::Wait
        }
    }

    /// Whether something that asked now would wait.
    pub fn closed(&self, now: i64, expiry: Option<i64>) -> bool {
        !Self::open(now, expiry) && !self.free(now)
    }

    /// The one let through reached the API.
    pub fn reached_api(&mut self) {
        self.inflight = None;
    }

    /// Whether what waits may ask again at `now`: the expiry moved past the
    /// window (the sign-in was renewed), the one before reached the API, or
    /// it has had [`MAX_WAIT`].
    pub fn tick(&mut self, now: i64, expiry: Option<i64>) -> bool {
        Self::open(now, expiry) || self.free(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPIRY: i64 = 10_000;

    #[test]
    fn outside_the_window_everything_goes() {
        let mut gate = Gate::default();
        for _ in 0..5 {
            assert_eq!(gate.admit(EXPIRY - WINDOW - 1, Some(EXPIRY)), Admit::Go);
        }
    }

    #[test]
    fn inside_the_window_one_goes_at_a_time() {
        let mut gate = Gate::default();
        let now = EXPIRY - 100;
        assert_eq!(gate.admit(now, Some(EXPIRY)), Admit::Go);
        assert_eq!(gate.admit(now + 1, Some(EXPIRY)), Admit::Wait);
        assert!(!gate.tick(now + 1, Some(EXPIRY)));
        gate.reached_api();
        assert!(gate.tick(now + 2, Some(EXPIRY)));
        assert_eq!(gate.admit(now + 2, Some(EXPIRY)), Admit::Go);
        assert_eq!(gate.admit(now + 2, Some(EXPIRY)), Admit::Wait);
    }

    #[test]
    fn all_go_at_once_once_the_expiry_moved() {
        let mut gate = Gate::default();
        let now = EXPIRY - 100;
        assert_eq!(gate.admit(now, Some(EXPIRY)), Admit::Go);
        assert_eq!(gate.admit(now, Some(EXPIRY)), Admit::Wait);
        let renewed = Some(now + 8 * 3600);
        assert!(gate.tick(now + 5, renewed));
        for _ in 0..3 {
            assert_eq!(gate.admit(now + 5, renewed), Admit::Go);
        }
    }

    #[test]
    fn a_dead_first_one_holds_the_rest_for_a_minute_at_most() {
        let mut gate = Gate::default();
        let now = EXPIRY - 100;
        assert_eq!(gate.admit(now, Some(EXPIRY)), Admit::Go);
        assert_eq!(gate.admit(now + MAX_WAIT - 1, Some(EXPIRY)), Admit::Wait);
        assert!(gate.tick(now + MAX_WAIT, Some(EXPIRY)));
        assert_eq!(gate.admit(now + MAX_WAIT, Some(EXPIRY)), Admit::Go);
    }

    #[test]
    fn no_expiry_never_waits() {
        let mut gate = Gate::default();
        for _ in 0..3 {
            assert_eq!(gate.admit(EXPIRY, None), Admit::Go);
        }
        assert!(!gate.closed(EXPIRY, None));
    }
}
