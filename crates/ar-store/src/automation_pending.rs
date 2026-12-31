//! The events waiting to set an automation off: added by [`raise`] with the change they come from, or by
//! [`RaiseEvent`] when there's none, and taken by [`RunEvents`] in the same transaction that records the run, so
//! none is lost at a restart or told twice.
//!
//! Events that come together run it once: it waits [`GATHER`] seconds after the last, [`GATHER_MOST`] after the
//! first at most. Then it runs once in [`PAUSE`] seconds and [`MOST_AN_HOUR`] times an hour at most, so automations
//! can't set each other off without end. Events past that wait too, up to [`MOST_WAITING`] of them.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use ar_data::{Actor, Entity, Error, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};

use crate::automation_events::{DOCUMENT_CHANGED, Event, for_script};
use crate::automations::{
    Action, Automation, StoredAutomation, Trigger, append_run, check_action, script_path, start_script,
};
use crate::bots::{Bot, invalid};
use crate::processes;

/// The variable that tells a script which events set it off, a JSON array.
pub const EVENTS_VARIABLE: &str = "AGENT_HUB_EVENTS";
/// The variable that tells a script which review its events are about.
pub const PULL_REQUEST_VARIABLE: &str = "AGENT_HUB_PULL_REQUEST";
/// The same under the name it had, for scripts from before.
pub const REVIEW_VARIABLE: &str = "AGENT_HUB_REVIEW";
/// The variable that tells a script whether the app is a different build from the one that ran
/// last, `1` or `0` (`on app started`).
pub const UPDATED_VARIABLE: &str = "AGENT_HUB_UPDATED";

/// How long an automation waits after an event for more of them, in seconds.
pub const GATHER: i64 = 5;
/// How long it waits after the first while they keep coming.
pub const GATHER_MOST: i64 = 30;
/// The least between two runs events set off.
pub const PAUSE: i64 = 60;
/// The most runs events set off in an hour.
pub const MOST_AN_HOUR: usize = 30;
/// The most events kept waiting: past it the oldest go, and are counted.
pub const MOST_WAITING: usize = 100;
const HOUR: i64 = 3600;

/// What waits for one automation, and when events last ran it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub bot: String,
    pub automation: String,
    /// Oldest first.
    #[serde(default)]
    pub events: Vec<Event>,
    /// How many older ones were let go.
    #[serde(default)]
    pub dropped: u32,
    /// When the first and last of what waits came (Unix seconds).
    #[serde(default)]
    pub first: i64,
    #[serde(default)]
    pub last: i64,
    /// When events ran it in the last hour, one for each run.
    #[serde(default)]
    pub ran: Vec<i64>,
    /// It's held at [`MOST_AN_HOUR`], which its bot was told.
    #[serde(default)]
    pub limited: bool,
}

impl Entity for Pending {
    const KIND: &'static str = "automation_pending";
    fn id(&self) -> String {
        format!("{}/{}", self.bot, self.automation)
    }
}

/// When what waits runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// At this time, which may have passed.
    At(i64),
    /// Not before this time: it ran as often as it may in an hour.
    Limited(i64),
}

impl Pending {
    fn ran_lately(&self, now: i64) -> impl Iterator<Item = i64> {
        // One from the future is from a clock set back since: it holds nothing up.
        self.ran.iter().copied().filter(move |at| (now - HOUR + 1..=now).contains(at))
    }

    /// When its events run it, if any wait.
    pub fn next(&self, now: i64) -> Option<Next> {
        if self.events.is_empty() {
            return None;
        }
        let ran: Vec<i64> = self.ran_lately(now).collect();
        if ran.len() >= MOST_AN_HOUR {
            return Some(Next::Limited(ran[ran.len() - MOST_AN_HOUR] + HOUR));
        }
        let gathered = if self.last > now { now } else { (self.last + GATHER).min(self.first + GATHER_MOST) };
        Some(Next::At(ran.last().map_or(gathered, |last| gathered.max(last + PAUSE))))
    }

    fn add(&mut self, event: Event, now: i64) {
        if self.events.is_empty() {
            self.first = now;
        }
        self.last = now;
        // A document is saved each time its writer pauses: only where it got to is worth telling.
        if event.event == DOCUMENT_CHANGED {
            self.events.retain(|old| (&old.event, &old.item, &old.by) != (&event.event, &event.item, &event.by));
        }
        self.events.push(event.bounded());
        let over = self.events.len().saturating_sub(MOST_WAITING);
        self.events.drain(..over);
        self.dropped += u32::try_from(over).unwrap_or(u32::MAX);
    }

    fn clear(&mut self) {
        self.events.clear();
        self.dropped = 0;
        self.limited = false;
    }
}

/// The automations with events waiting.
///
/// # Errors
/// They can't be read.
pub fn waiting(read: &Reader<'_>) -> Result<Vec<Pending>, Error> {
    read.filter::<Pending>("json_array_length(body, '$.events') > 0", &[])
}

/// The automations held at their limit of runs an hour, as `<bot>/<id>`.
///
/// # Errors
/// They can't be read.
pub fn limited(read: &Reader<'_>) -> Result<BTreeSet<String>, Error> {
    Ok(read.filter::<Pending>("json_extract(body, '$.limited')", &[])?.iter().map(Entity::id).collect())
}

/// The automations that wait for an event: on, with runs left, of a bot in use.
fn listening(read: &Reader<'_>) -> Result<Vec<StoredAutomation>, Error> {
    let mut found = read.filter::<StoredAutomation>(
        "json_extract(body, '$.trigger.type') = 'on' AND json_extract(body, '$.enabled')",
        &[],
    )?;
    if !found.is_empty() {
        let bots: BTreeSet<String> =
            read.all::<Bot>()?.into_iter().filter(|bot| bot.deleted.is_none()).map(|bot| bot.id).collect();
        found.retain(|stored| bots.contains(&stored.bot) && !stored.automation.finished());
    }
    Ok(found)
}

/// Whether any automation waits for one of the kinds `events`: whether raising one is worth it.
///
/// # Errors
/// The automations can't be read.
pub fn awaited(read: &Reader<'_>, events: &[&str]) -> Result<bool, Error> {
    Ok(listening(read)?.iter().any(|stored| {
        matches!(&stored.automation.trigger, Trigger::On { event: wanted, .. } if events.contains(&wanted.as_str()))
    }))
}

/// Keeps each of `events` for the automations it matches, in the transaction of the change it comes from.
///
/// # Errors
/// The automations, or what waits for them, can't be read.
pub fn raise(tx: &mut Tx<'_>, events: &[Event], at: i64) -> Result<(), Refused> {
    if events.is_empty() {
        return Ok(());
    }
    for stored in listening(&tx.read()).map_err(invalid)? {
        let Trigger::On { event: wanted, filters } = &stored.automation.trigger else { continue };
        let mut matching = events.iter().filter(|event| event.matches(wanted, filters, &stored.bot)).peekable();
        if matching.peek().is_none() {
            continue;
        }
        let mut pending = of(tx, &stored.bot, &stored.automation.id)?;
        matching.for_each(|event| pending.add(event.clone(), at));
        tx.put(&pending);
    }
    Ok(())
}

/// Something happened that isn't a change to the data, such as a turn's end: each event is kept for the automations it matches.
#[derive(Debug)]
pub struct RaiseEvent {
    pub events: Vec<Event>,
    pub at: i64,
}

impl ar_data::Action for RaiseEvent {
    fn name(&self) -> &'static str {
        "automation.raise_event"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        app_only(tx)?;
        raise(tx, &self.events, self.at)
    }
}

fn app_only(tx: &Tx<'_>) -> Result<(), Refused> {
    if matches!(tx.actor(), Actor::App) {
        Ok(())
    } else {
        Err(Refused::NotAllowed("Only the app sets automations off".into()))
    }
}

fn of(tx: &Tx<'_>, bot: &str, id: &str) -> Result<Pending, Refused> {
    Ok(tx.read().get::<Pending>(&format!("{bot}/{id}")).map_err(invalid)?.unwrap_or_else(|| Pending {
        bot: bot.to_owned(),
        automation: id.to_owned(),
        ..Pending::default()
    }))
}

/// Drops what waits for automation `id` of `bot`: it was paused, or waits for something else now. How often it
/// ran stays, so that pausing it is no way around its limits.
pub(crate) fn clear(tx: &mut Tx<'_>, bot: &str, id: &str) -> Result<(), Refused> {
    let mut pending = of(tx, bot, id)?;
    if !pending.events.is_empty() || pending.limited {
        pending.clear();
        tx.put(&pending);
    }
    Ok(())
}

/// Forgets automation `id` of `bot`, which is gone.
pub(crate) fn forget(tx: &mut Tx<'_>, bot: &str, id: &str) -> Result<(), Refused> {
    let key = format!("{bot}/{id}");
    if tx.read().get::<Pending>(&key).map_err(invalid)?.is_some() {
        tx.delete::<Pending>(&key);
    }
    Ok(())
}

/// What [`RunEvents`] took for the app to carry out: a message to the bot, or a task to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    pub automation: Automation,
    pub events: Vec<Event>,
    pub dropped: u32,
}

/// Runs automation `id` of `bot` on what waits for it, if it's time at `at`: the events are taken and the run
/// recorded together. A script starts here, once for each thing its events are about, as many as there's room
/// for; the rest wait their turn.
#[derive(Debug)]
pub struct RunEvents {
    bot: String,
    id: String,
    at: i64,
    thread: String,
    home: PathBuf,
    taken: Mutex<Option<Taken>>,
}

impl RunEvents {
    /// `thread` and `home` are the bot's.
    pub fn new(bot: &str, id: &str, at: i64, thread: &str, home: PathBuf) -> Self {
        let (bot, id, thread) = (bot.to_owned(), id.to_owned(), thread.to_owned());
        Self { bot, id, at, thread, home, taken: Mutex::new(None) }
    }

    /// What it took, once applied, unless it ran a script or it wasn't time.
    pub fn take(&self) -> Option<Taken> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Starts the script for as many items as may run now; how many runs that was.
    fn run_scripts(
        &self,
        tx: &mut Tx<'_>,
        stored: &mut StoredAutomation,
        pending: &mut Pending,
    ) -> Result<usize, Refused> {
        let Action::RunScript { script, .. } = &stored.automation.action else { return Ok(0) };
        let name = match check_action(&stored.automation.action).and_then(|()| script_path(script)) {
            Ok(name) => name,
            Err(why) => {
                pending.clear();
                append_run(tx, stored, self.at, &format!("Couldn't start: {why}"))?;
                return Ok(1);
            }
        };
        let live = processes::live_runs(&tx.read(), &self.bot, &name).map_err(invalid)?;
        let room = processes::RUNS_AT_ONCE
            .saturating_sub(live)
            .min(MOST_AN_HOUR - pending.ran_lately(self.at).count())
            .min(stored.automation.runs_left().map_or(usize::MAX, |left| left as usize));
        let mut items: Vec<String> = Vec::new();
        for event in &pending.events {
            if !items.contains(&event.item) {
                items.push(event.item.clone());
            }
        }
        items.truncate(room);
        for item in &items {
            let events: Vec<Event> = pending.events.extract_if(.., |event| event.item == *item).collect();
            let mut env = vec![(EVENTS_VARIABLE.to_owned(), for_script(&events))];
            if let Some(key) = events.iter().find_map(Event::pull_request_key) {
                env.push((PULL_REQUEST_VARIABLE.to_owned(), key.to_owned()));
                env.push((REVIEW_VARIABLE.to_owned(), key.to_owned()));
            }
            if let Some(updated) = events.iter().rev().find_map(|event| event.updated) {
                env.push((UPDATED_VARIABLE.to_owned(), u8::from(updated).to_string()));
            }
            start_script(tx, stored, self.at, &self.thread, &self.home, env)?;
        }
        if pending.events.is_empty() {
            pending.dropped = 0;
        }
        Ok(items.len())
    }
}

impl ar_data::Action for RunEvents {
    fn name(&self) -> &'static str {
        "automation.run_events"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        app_only(tx)?;
        let mut pending = of(tx, &self.bot, &self.id)?;
        if !matches!(pending.next(self.at), Some(Next::At(at)) if at <= self.at) {
            return Ok(());
        }
        let found = tx.read().get::<StoredAutomation>(&pending.id()).map_err(invalid)?;
        let Some(mut stored) = found.filter(|stored| stored.automation.enabled && !stored.automation.finished()) else {
            return clear(tx, &self.bot, &self.id);
        };
        let runs = match &stored.automation.action {
            Action::RunScript { .. } => self.run_scripts(tx, &mut stored, &mut pending)?,
            action => {
                let outcome = if matches!(action, Action::CreateTask { .. }) { "Making a task" } else { "Sent" };
                append_run(tx, &mut stored, self.at, outcome)?;
                *self.taken.lock().unwrap_or_else(PoisonError::into_inner) = Some(Taken {
                    automation: stored.automation.clone(),
                    events: std::mem::take(&mut pending.events),
                    dropped: std::mem::take(&mut pending.dropped),
                });
                1
            }
        };
        if runs == 0 {
            return Ok(());
        }
        if stored.automation.finished() {
            pending.clear();
        }
        pending.limited = false;
        pending.ran = pending.ran_lately(self.at).chain(std::iter::repeat_n(self.at, runs)).collect();
        tx.put(&pending);
        Ok(())
    }
}

/// Automation `id` of `bot` is held at its limit of runs an hour, and its bot is being told.
#[derive(Debug)]
pub struct NoteLimited {
    pub bot: String,
    pub id: String,
}

impl ar_data::Action for NoteLimited {
    fn name(&self) -> &'static str {
        "automation.note_limited"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        app_only(tx)?;
        let mut pending = of(tx, &self.bot, &self.id)?;
        if !pending.events.is_empty() && !pending.limited {
            pending.limited = true;
            tx.put(&pending);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use ar_data::Hub;
    use jiff::tz::TimeZone;

    use super::*;
    use crate::automations::{AutomationAction, AutomationStore, of as automations_of, parse_trigger};
    use crate::bots::BotAction;
    use crate::processes::{Process, ProcessAction, Stopped};
    use crate::testing::whole;

    const FILES: &str = "on files changed repo:/p";

    fn store_bot(hub: &Hub, id: &str) {
        let bot: Bot = serde_json::from_value(serde_json::json!({
            "version": 3, "id": id, "name": id, "agent": "claude", "thread": format!("{id}-home"), "created": 1
        }))
        .unwrap();
        hub.apply(&Actor::App, &BotAction::Create(bot)).unwrap();
    }

    fn message() -> Action {
        Action::Message { text: "Look".into() }
    }

    fn script() -> Action {
        Action::RunScript { script: "look.sh".into(), args: Vec::new(), timeout_minutes: None }
    }

    /// A hub with bob, whose automation `a1` does `action` on `trigger`.
    fn hub_with(trigger: &str, action: Action, max_runs: Option<u32>) -> Arc<Hub> {
        let hub = Arc::new(Hub::in_memory().unwrap());
        store_bot(&hub, "bob");
        let trigger = parse_trigger(&whole(trigger), &TimeZone::UTC).unwrap();
        AutomationStore::new(hub.clone(), "bob").add("Watch", trigger, action, max_runs, 0).unwrap();
        hub
    }

    fn file(path: &str) -> Event {
        Event::file_changed(0, Path::new(&whole("/p")), path)
    }

    fn review(id: &str) -> Event {
        Event {
            event: "pull_request.waiting".into(),
            item: format!("pull_request:{id}"),
            text: format!("{id} waits."),
            waiting_on: Some("operator".into()),
            ..Event::default()
        }
    }

    fn raise(hub: &Hub, at: i64, events: Vec<Event>) {
        hub.apply(&Actor::App, &RaiseEvent { events, at }).unwrap();
    }

    fn run(hub: &Hub, at: i64) -> Option<Taken> {
        let run = RunEvents::new("bob", "a1", at, "bob-home", whole("/home/bob").into());
        hub.apply(&Actor::App, &run).unwrap();
        run.take()
    }

    fn pending(hub: &Hub) -> Pending {
        hub.read(|read| read.get::<Pending>("bob/a1")).unwrap().unwrap_or_default()
    }

    fn scripts(hub: &Hub) -> Vec<Process> {
        hub.read(processes::all).unwrap()
    }

    fn variable(process: &Process, name: &str) -> Option<String> {
        process.env.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    }

    fn texts(taken: &Taken) -> Vec<&str> {
        taken.events.iter().map(|event| event.text.as_str()).collect()
    }

    #[test]
    fn events_that_come_together_run_it_once() {
        let hub = hub_with(FILES, message(), None);
        raise(&hub, 100, vec![file("a")]);
        raise(&hub, 103, vec![file("b")]);
        assert_eq!(pending(&hub).next(103), Some(Next::At(108)), "five seconds after the last");
        assert_eq!(run(&hub, 107), None);
        let taken = run(&hub, 108).unwrap();
        assert_eq!(texts(&taken), ["\"a\" changed in p.", "\"b\" changed in p."]);
        assert_eq!(run(&hub, 200), None, "taken once");
        let automation = hub.read(|read| automations_of(read, "bob")).unwrap().remove(0);
        assert_eq!((automation.runs, automation.last_run), (1, Some(108)));
        // While they keep coming it runs half a minute after the first.
        for at in (300..=340).step_by(4) {
            raise(&hub, at, vec![file("c")]);
        }
        assert_eq!(pending(&hub).next(340), Some(Next::At(330)));
    }

    #[test]
    fn it_runs_once_a_minute_and_what_comes_meanwhile_waits() {
        let hub = hub_with(FILES, message(), None);
        raise(&hub, 100, vec![file("a")]);
        assert!(run(&hub, 105).is_some());
        raise(&hub, 110, vec![file("b")]);
        assert_eq!(pending(&hub).next(110), Some(Next::At(165)));
        assert_eq!(run(&hub, 164), None);
        assert_eq!(run(&hub, 165).unwrap().events.len(), 1, "held, not dropped");
    }

    #[test]
    fn past_thirty_runs_in_an_hour_it_waits_and_says_so_until_one_is_an_hour_old() {
        let hub = hub_with(FILES, message(), None);
        for n in 0..30 {
            raise(&hub, 1000 + n * 60, vec![file("a")]);
            assert!(run(&hub, 1005 + n * 60).is_some(), "{n}");
        }
        raise(&hub, 2800, vec![file("a")]);
        assert_eq!(pending(&hub).next(2805), Some(Next::Limited(1005 + 3600)));
        assert_eq!(run(&hub, 2900), None);
        hub.apply(&Actor::App, &NoteLimited { bot: "bob".into(), id: "a1".into() }).unwrap();
        assert!(hub.read(limited).unwrap().contains("bob/a1"));
        // Pausing it is no way around.
        let store = AutomationStore::new(hub.clone(), "bob");
        store.update("a1", |automation| automation.enabled = false).unwrap();
        store.update("a1", |automation| automation.enabled = true).unwrap();
        raise(&hub, 3000, vec![file("b")]);
        assert_eq!(run(&hub, 3100), None);
        assert!(run(&hub, 4605).is_some());
        assert_eq!(hub.read(limited).unwrap(), BTreeSet::new());
    }

    #[test]
    fn the_oldest_past_a_hundred_go_and_are_counted() {
        let hub = hub_with(FILES, message(), None);
        raise(&hub, 100, (0..130).map(|n| file(&n.to_string())).collect());
        let taken = run(&hub, 105).unwrap();
        assert_eq!((taken.events.len(), taken.dropped), (100, 30));
        assert_eq!(taken.events[0].path.as_deref(), Some("30"));
        assert_eq!(pending(&hub).dropped, 0);
    }

    #[test]
    fn what_waits_outlives_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        {
            let hub = Arc::new(Hub::open(&path).unwrap());
            store_bot(&hub, "bob");
            let trigger = parse_trigger(&whole(FILES), &TimeZone::UTC).unwrap();
            AutomationStore::new(hub.clone(), "bob").add("Watch", trigger, message(), None, 0).unwrap();
            raise(&hub, 100, vec![file("a")]);
        }
        let hub = Hub::open(&path).unwrap();
        assert_eq!(hub.read(waiting).unwrap().len(), 1);
        assert!(run(&hub, 5000).is_some());
        drop(hub);
        assert_eq!(Hub::open(&path).unwrap().read(waiting).unwrap().len(), 0);
    }

    #[test]
    fn a_script_runs_once_for_each_thing_as_there_is_room() {
        let hub = hub_with("on pull request waiting", script(), None);
        let mut events: Vec<Event> = (1..=7).map(|n| review(&format!("PR-{n}"))).collect();
        events.push(review("PR-1"));
        raise(&hub, 100, events);
        assert_eq!(run(&hub, 105), None, "nothing for the app to carry out");
        let started = scripts(&hub);
        assert_eq!(started.len(), 5);
        assert_eq!(variable(&started[0], REVIEW_VARIABLE).as_deref(), Some("PR-1"));
        let given: Vec<serde_json::Value> =
            serde_json::from_str(&variable(&started[0], EVENTS_VARIABLE).unwrap()).unwrap();
        assert_eq!(given.len(), 2, "both of that review");
        assert_eq!(variable(&started[1], REVIEW_VARIABLE).as_deref(), Some("PR-2"));
        assert_eq!(pending(&hub).events.len(), 2);
        // The other two wait while all five run, then start.
        run(&hub, 170);
        assert_eq!(scripts(&hub).len(), 5);
        hub.apply(&Actor::App, &ProcessAction::StopScripts { bot: "bob".into(), why: Stopped::BotPaused }).unwrap();
        run(&hub, 180);
        assert_eq!(scripts(&hub).len(), 7);
        assert_eq!(pending(&hub).events, []);
        assert_eq!(hub.read(|read| automations_of(read, "bob")).unwrap()[0].runs, 7);
    }

    #[test]
    fn a_script_gets_the_key_people_see_in_both_variables() {
        let hub = hub_with("on pull request waiting", script(), None);
        raise(&hub, 100, vec![Event { review: Some("demo#19".into()), ..review("q1") }]);
        run(&hub, 105);
        let started = scripts(&hub);
        for name in [PULL_REQUEST_VARIABLE, REVIEW_VARIABLE] {
            assert_eq!(variable(&started[0], name).as_deref(), Some("demo#19"), "{name}");
        }
    }

    #[test]
    fn a_script_is_told_whether_the_app_was_updated() {
        for (updated, value) in [(true, "1"), (false, "0")] {
            let hub = hub_with("on app started", script(), None);
            raise(&hub, 100, vec![Event::app_started(100, updated)]);
            run(&hub, 105);
            let started = scripts(&hub);
            assert_eq!(variable(&started[0], UPDATED_VARIABLE).as_deref(), Some(value));
            assert_eq!(variable(&started[0], REVIEW_VARIABLE), None);
        }
    }

    #[test]
    fn a_count_of_runs_ends_it_and_what_still_waited_goes() {
        let hub = hub_with("on pull request waiting", script(), Some(1));
        raise(&hub, 100, vec![review("PR-1"), review("PR-2")]);
        run(&hub, 105);
        assert_eq!(scripts(&hub).len(), 1);
        assert_eq!(pending(&hub).events, []);
        raise(&hub, 200, vec![review("PR-3")]);
        assert_eq!(pending(&hub).events, [], "it has no runs left");
    }

    #[test]
    fn nothing_waits_for_one_paused_changed_deleted_or_of_a_deleted_bot() {
        let hub = hub_with(FILES, message(), None);
        let store = AutomationStore::new(hub.clone(), "bob");
        let waits = || hub.read(waiting).unwrap().len();
        let mut at = 100;
        let mut again = || {
            at += 100;
            raise(&hub, at, vec![file("a")]);
        };
        again();
        assert_eq!(waits(), 1);
        store.update("a1", |automation| automation.name = "Other".into()).unwrap();
        assert_eq!(waits(), 1, "a new name changes nothing");
        store.update("a1", |automation| automation.enabled = false).unwrap();
        assert_eq!(waits(), 0);
        again();
        assert_eq!(waits(), 0, "paused");
        store.update("a1", |automation| automation.enabled = true).unwrap();
        again();
        let other = parse_trigger(&whole("on files changed repo:/q"), &TimeZone::UTC).unwrap();
        store.update("a1", |automation| automation.trigger = other).unwrap();
        assert_eq!(waits(), 0, "it waits for something else");
        store
            .update("a1", |automation| automation.trigger = parse_trigger(&whole(FILES), &TimeZone::UTC).unwrap())
            .unwrap();
        again();
        assert_eq!(waits(), 1);
        hub.apply(&Actor::App, &BotAction::Delete { id: "bob".into(), at: 1 }).unwrap();
        assert_eq!(waits(), 0);
        again();
        assert_eq!(waits(), 0, "its bot is in the trash");
        hub.apply(&Actor::App, &BotAction::Restore { id: "bob".into() }).unwrap();
        store.update("a1", |automation| automation.enabled = true).unwrap();
        again();
        assert!(store.remove("a1").unwrap());
        assert_eq!(hub.read(|read| read.count_where::<Pending>("1 = 1", &[])).unwrap(), 0);
    }

    #[test]
    fn only_the_app_raises_and_runs_events() {
        let hub = hub_with(FILES, message(), None);
        let bot = Actor::Bot { id: "bob".into() };
        assert!(hub.apply(&bot, &RaiseEvent { events: vec![file("a")], at: 1 }).is_err());
        assert!(hub.apply(&bot, &RunEvents::new("bob", "a1", 1, "t", whole("/h").into())).is_err());
        assert!(hub.read(|read| awaited(read, &["files.changed"])).unwrap());
        assert!(!hub.read(|read| awaited(read, &["app.started"])).unwrap());
    }

    #[test]
    fn the_run_of_a_task_is_told_what_came_of_it() {
        let action = Action::CreateTask { title: "Fix".into(), purpose: String::new(), repo: None };
        let hub = hub_with(FILES, action, None);
        raise(&hub, 100, vec![file("a")]);
        assert!(run(&hub, 105).is_some());
        let store = AutomationStore::new(hub.clone(), "bob");
        assert_eq!(store.runs(1)[0].outcome, "Making a task");
        let done =
            AutomationAction::Outcome { bot: "bob".into(), id: "a1".into(), at: 105, outcome: "Made AH-1".into() };
        hub.apply(&Actor::App, &done).unwrap();
        assert_eq!(store.runs(1)[0].outcome, "Made AH-1");
        assert_eq!(store.get("a1").unwrap().runs, 1);
    }
}
