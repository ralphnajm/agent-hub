//! Turns the chats marked unread into entries of the inbox, which alone says what's new now, and drops the marks:
//! `unread_threads`, a map of each repo's thread ids in the saved UI state.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx, ui_state};
use ar_tasks::{ThreadRef, inbox};

pub const SCRIPT: Script = Script { name: "2026_12_31_unread_chats_in_the_inbox", run };

const MARKS: &str = "unread_threads";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let Some(row) = run.read(|read| EntityRow::matching(read, ui_state::KIND, "id = ?2", &[&MARKS]))?.pop() else {
        return Ok(0);
    };
    let marks: BTreeMap<PathBuf, BTreeSet<String>> =
        serde_json::from_value(row.body["value"].clone()).unwrap_or_else(|err| {
            tracing::warn!("Dropped unreadable unread marks: {err}");
            BTreeMap::new()
        });
    let unread = marks
        .into_iter()
        .flat_map(|(repo, ids)| ids.into_iter().map(move |id| ThreadRef { repo: repo.clone(), id }))
        .collect();
    run.apply(&MarksAsEntries { row, unread })?;
    Ok(1)
}

struct MarksAsEntries {
    row: EntityRow,
    unread: Vec<ThreadRef>,
}

impl Action for MarksAsEntries {
    fn name(&self) -> &'static str {
        "inbox.unread_chats"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        inbox::tell_unread_chats(tx, &self.unread)?;
        self.row.delete(tx, ui_state::KIND);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_agents::transcript::Item;
    use ar_data::{Actor, Hub};
    use ar_store::bots::{Bot, BotAction};
    use ar_store::thread_data::{ThreadAction, TranscriptAction};
    use ar_store::threads::ThreadMeta;
    use ar_tasks::inbox::{InboxAction, News, Subject, What};
    use ar_tasks::{NewTask, Op, Role, TaskAction, TaskId};
    use serde_json::json;

    use super::*;
    use crate::migrations::run_one;

    struct Marks(serde_json::Value);

    impl Action for Marks {
        fn name(&self) -> &'static str {
            "test.marks"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            let body = json!({ "key": MARKS, "value": self.0 });
            EntityRow { id: MARKS.into(), body }.put(tx, ui_state::KIND);
            Ok(())
        }
    }

    fn agent(text: &str, at: i64) -> Item {
        Item::Agent { text: text.into(), at: Some(at), ends_turn: true }
    }

    #[test]
    fn unread_chats_are_entries_and_the_marks_go_once() {
        let hub = Hub::in_memory().unwrap();
        let app = |action: &dyn Action| hub.apply(&Actor::App, action).unwrap();
        let bot: Bot = serde_json::from_value(json!({
            "version": 3, "id": "hubie", "name": "Hubie", "agent": "hub", "thread": "home", "created": 1
        }))
        .unwrap();
        app(&BotAction::Create(bot));
        let error = Item::Error { text: "Overloaded".into(), hint: None, detail: None };
        let threads = [
            ("chat", json!(["operator"]), vec![agent("Older", 10), agent("It's\nblue", 20)]),
            ("failed", json!(["operator"]), vec![agent("Older", 10), error]),
            ("home", json!(["operator"]), vec![agent("The index is ready", 30), agent("NO_REPLY", 40)]),
            // Not chats of theirs: a ticket's, and a bot's worker.
            ("ticket", json!(["operator"]), vec![agent("Working", 10)]),
            ("worker", json!([{ "bot": "hubie" }]), vec![agent("Working", 10)]),
            // With entries already: one that still waits, one of before the reply, and one that was read after it.
            ("asks", json!(["operator"]), vec![agent("Let me ask", 99)]),
            ("before", json!(["operator"]), vec![agent("Later", 99)]),
            ("after", json!(["operator"]), vec![agent("Earlier", 10)]),
        ];
        let repo = PathBuf::from("/work/app");
        for (id, participants, items) in &threads {
            let meta: ThreadMeta = serde_json::from_value(json!({
                "id": id, "agent": "hub", "title": id, "created": 1, "updated": 50, "participants": participants
            }))
            .unwrap();
            app(&ThreadAction::Create { repo: repo.clone(), meta });
            let items = items.iter().cloned().enumerate().collect();
            app(&TranscriptAction::Write { thread: (*id).into(), items, entries: Vec::new() });
        }
        app(&TaskAction::new(Role::App, Op::Create(NewTask { title: "Work".into(), ..NewTask::default() })));
        let thread = ThreadRef { repo: repo.clone(), id: "ticket".into() };
        app(&TaskAction::new(Role::App, Op::Attach { id: TaskId(1), thread, executing: true }));
        for (id, what) in [("asks", What::Asks), ("before", What::Failed), ("after", What::Failed)] {
            let subject = Subject::Thread(id.into());
            let news = News {
                subject: subject.clone(),
                what,
                by: None,
                excerpt: "Told".into(),
                private: false,
                place: None,
                at: 50,
            };
            app(&InboxAction::Happened(news));
            hub.apply(&Actor::Operator, &InboxAction::Read(subject)).unwrap();
        }
        let ids: Vec<&str> = threads.iter().map(|(id, ..)| *id).chain(["missing"]).collect();
        app(&Marks(json!({ "/work/app": ids })));

        assert_eq!(run_one(&hub, SCRIPT), 1);
        let inbox = hub.read(inbox::load).unwrap();
        let entries: Vec<_> = inbox
            .entries
            .iter()
            .map(|entry| {
                (entry.subject.to_string(), entry.what.clone(), entry.excerpt.as_str(), entry.at, entry.unread)
            })
            .collect();
        let entry = |id: &str, what, excerpt, at, unread| (format!("thread:{id}"), what, excerpt, at, unread);
        assert_eq!(
            entries,
            [
                entry("before", What::Replied, "Later", 99, true),
                entry("failed", What::Failed, "Overloaded", 50, true),
                entry("asks", What::Asks, "Told", 50, false),
                entry("after", What::Failed, "Told", 50, false),
                entry("home", What::Replied, "The index is ready", 30, true),
                entry("chat", What::Replied, "It's blue", 20, true),
            ]
        );
        let marks =
            |hub: &Hub| hub.read(|read| EntityRow::matching(read, ui_state::KIND, "id = ?2", &[&MARKS])).unwrap().len();
        assert_eq!(marks(&hub), 0);
        // Run again, it changes nothing, also once one was deleted.
        hub.apply(&Actor::Operator, &InboxAction::Delete(Subject::Thread("chat".into()))).unwrap();
        let left = hub.read(inbox::load).unwrap();
        assert_eq!(run_one(&hub, SCRIPT), 0);
        assert_eq!(hub.read(inbox::load).unwrap(), left);
    }
}
