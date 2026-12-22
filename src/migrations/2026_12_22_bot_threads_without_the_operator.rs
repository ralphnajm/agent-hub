//! Makes each thread one party's. The operator used to join a bot's thread by
//! writing or answering in it, which had it ask them and notify them from then
//! on. They only read it now, so a thread two take part in keeps its starter,
//! the one it works for, and a bot's own chat is the operator's alone,
//! whatever ticket the bot worked on in it. Bots' threads also leave the unread
//! marks, where nothing would clear them. Messages the operator wrote in such a
//! thread stay in it as theirs.

use std::collections::BTreeSet;

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Entity, Error, Reader, Refused, Tx};
use ar_store::thread_data::StoredThread;
use ar_store::threads::{Participant, Participants};
use ar_tasks::participants::bot_of;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCRIPT: Script = Script { name: "2026_12_22_bot_threads_without_the_operator", run };

/// Threads more than one takes part in.
pub(super) const SHARED: &str = "json_array_length(body, '$.participants') > 1";

#[derive(Deserialize, Serialize)]
struct UnreadRow {
    key: String,
    value: Value,
}

impl Entity for UnreadRow {
    const KIND: &'static str = ar_data::ui_state::KIND;

    fn id(&self) -> String {
        self.key.clone()
    }
}

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let homes = run.read(homes)?;
    let threads = run.read(|read| shared(read, &homes))?;
    let mut count = threads.len();
    if count > 0 {
        run.apply(&OneParty(threads))?;
    }
    if let Some((row, dropped)) = run.read(|read| read_marks(read, &homes))? {
        run.apply(&WithoutBotsThreads(row))?;
        count += dropped;
    }
    Ok(count)
}

/// The bots' own chats, deleted bots' too.
fn homes(read: &Reader<'_>) -> Result<BTreeSet<String>, Error> {
    Ok(ar_store::bots::all(read)?.into_iter().map(|bot| bot.thread).collect())
}

/// The threads that aren't one party's, as they should be.
fn shared(read: &Reader<'_>, homes: &BTreeSet<String>) -> Result<Vec<StoredThread>, Error> {
    let operators = Participants::started_by(Participant::Operator);
    let mut threads: Vec<StoredThread> = read
        .filter::<StoredThread>(SHARED, &[])?
        .into_iter()
        .filter(|thread| !homes.contains(&thread.meta.id))
        .filter_map(|mut thread| {
            thread.meta.participants = Participants::started_by(thread.meta.participants.starter()?.clone());
            Some(thread)
        })
        .collect();
    for home in homes {
        if let Some(mut thread) = read.get::<StoredThread>(home)?
            && !thread.meta.participants.is_empty()
            && thread.meta.participants != operators
        {
            thread.meta.participants = operators.clone();
            threads.push(thread);
        }
    }
    Ok(threads)
}

/// The unread marks without those of bots' threads, and how many there were, if any.
fn read_marks(read: &Reader<'_>, homes: &BTreeSet<String>) -> Result<Option<(UnreadRow, usize)>, Error> {
    let Some(mut row) = read.get::<UnreadRow>("unread_threads")? else { return Ok(None) };
    let Some(repos) = row.value.as_object_mut() else { return Ok(None) };
    let mut dropped = 0;
    for ids in repos.values_mut().filter_map(Value::as_array_mut) {
        let mut kept = Vec::with_capacity(ids.len());
        for id in ids.drain(..) {
            let thread = id.as_str().map(|id| read.get::<StoredThread>(id)).transpose()?.flatten();
            let bots = thread
                .is_some_and(|thread| bot_of(&thread.meta.participants, homes.contains(&thread.meta.id)).is_some());
            if bots {
                dropped += 1;
            } else {
                kept.push(id);
            }
        }
        *ids = kept;
    }
    repos.retain(|_, ids| ids.as_array().is_none_or(|ids| !ids.is_empty()));
    Ok((dropped > 0).then_some((row, dropped)))
}

struct OneParty(Vec<StoredThread>);

impl Action for OneParty {
    fn name(&self) -> &'static str {
        "thread.one_party"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        for thread in &self.0 {
            tx.put(thread);
        }
        Ok(())
    }
}

struct WithoutBotsThreads(UnreadRow);

impl Action for WithoutBotsThreads {
    fn name(&self) -> &'static str {
        "ui_state.unread_without_bots_threads"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        tx.put(&self.0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ar_data::{Actor, Hub};
    use ar_store::bots::{Bot, BotAction};
    use ar_store::thread_data::ThreadAction;
    use ar_store::threads::ThreadMeta;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_thread_keeps_its_starter_and_a_bots_own_chat_the_operator_once() {
        let hub = Hub::in_memory().unwrap();
        let app = Actor::App;
        for (id, deleted) in [("hubie", None), ("gone", Some(5))] {
            let bot: Bot = serde_json::from_value(json!({
                "version": 3, "id": id, "name": id, "agent": "claude", "thread": format!("{id}-home"), "created": 1
            }))
            .unwrap();
            hub.apply(&app, &BotAction::Create(bot)).unwrap();
            if let Some(at) = deleted {
                hub.apply(&app, &BotAction::Delete { id: id.into(), at }).unwrap();
            }
        }
        let bot = json!({ "bot": "hubie" });
        let before = [
            ("chat", json!(["operator"])),
            ("worker", json!([bot])),
            ("joined", json!([bot, "operator"])),
            // The operator's, which a bot took part in.
            ("theirs", json!(["operator", bot])),
            ("hubie-home", json!(["operator", bot])),
            // A home the bot's ticket made look like a worker.
            ("gone-home", json!([{ "bot": "gone" }])),
        ];
        for (id, participants) in before {
            let meta: ThreadMeta = serde_json::from_value(json!({
                "id": id, "agent": "claude", "title": id, "created": 1, "updated": 1, "participants": participants
            }))
            .unwrap();
            let create = ThreadAction::Create { repo: PathBuf::from("/work/app"), meta };
            hub.apply(&app, &create).unwrap();
        }
        let unread = json!({ "/work/app": ["chat", "joined", "hubie-home", "missing"], "/work/other": ["worker"] });
        let row = UnreadRow { key: "unread_threads".into(), value: unread };
        hub.apply(&app, &WithoutBotsThreads(row)).unwrap();

        // Four threads and two marks.
        assert_eq!(super::super::run_one(&hub, SCRIPT), 6);
        let participants = |id: &str| {
            let thread = hub.read(|read| read.get::<StoredThread>(id)).unwrap().unwrap();
            serde_json::to_value(&thread.meta.participants).unwrap()
        };
        for id in ["chat", "theirs", "hubie-home", "gone-home"] {
            assert_eq!(participants(id), json!(["operator"]), "{id}");
        }
        for id in ["worker", "joined"] {
            assert_eq!(participants(id), json!([bot]), "{id}");
        }
        let row = hub.read(|read| read.get::<UnreadRow>("unread_threads")).unwrap().unwrap();
        assert_eq!(row.value, json!({ "/work/app": ["chat", "hubie-home", "missing"] }));
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0, "once");
    }
}
