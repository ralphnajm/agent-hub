//! Keeps the type of the workflow state each hosted ticket is in (`remote_state.kind`), which says
//! whether it's in Triage: until now only the state's id, name and color were kept, and a pull
//! writes a ticket again only when it changed there. The types are read off the connection's
//! states; a state the team no longer has is left for the next pull. A team whose Triage comes
//! before its Backlog had Backlog sent as Triage, so taking a ticket out of Triage would have sent
//! nothing: Backlog is sent as the backlog state there.

use ar_data::Error;
use ar_data::data_migrations::{Run, Script};
use ar_tasks::{LearnTriage, without_triage};

pub const SCRIPT: Script = Script { name: "2026_12_29_linear_triage_states", run };

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let count = run.read(without_triage)?;
    if count > 0 {
        run.apply(&LearnTriage)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use ar_tasks::connection::{StateMap, WorkflowState};
    use ar_tasks::model::Status;
    use ar_tasks::remote::Host;
    use ar_tasks::{Connection, TaskId};
    use serde_json::json;

    use super::*;
    use crate::migrations::run_one;
    use crate::migrations::split_task_assignments::CombinedAssignment;

    #[derive(Debug)]
    struct Before;

    impl ar_data::Action for Before {
        fn name(&self) -> &'static str {
            "test.before_linear_triage_states"
        }

        fn apply(&self, tx: &mut ar_data::Tx<'_>) -> Result<(), ar_data::Refused> {
            let state =
                |id: &str, kind: &str| WorkflowState { id: id.into(), name: id.into(), kind: kind.into(), color: None };
            let mut connection = Connection::new(Host::Linear);
            let states = vec![state("triage", "triage"), state("back", "backlog"), state("todo", "unstarted")];
            let mut first = StateMap::build(states.clone());
            first.out = vec![(Status::Backlog, "triage".into()), (Status::ToDo, "todo".into())];
            connection.states.insert("first".into(), first);
            // This one's user keeps Backlog here.
            let mut local = StateMap { local: vec![Status::Backlog], ..StateMap::default() };
            local.merge(states);
            connection.states.insert("local".into(), local);
            tx.put(&connection);
            for (n, remote) in [(1, "triage"), (2, "back"), (3, "gone")] {
                tx.put(&CombinedAssignment(json!({
                    "id": format!("t{n}"), "title": "t", "status": "backlog",
                    "created_by": {"type": "operator"}, "created": 1, "updated": 2, "documents": [],
                    "remote": {"host": "linear", "connection": "linear", "id": format!("i{n}")},
                    "remote_state": {"id": remote, "name": remote},
                })));
            }
            Ok(())
        }
    }

    #[test]
    fn tickets_learn_their_states_type_and_backlog_is_no_longer_sent_as_triage() {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Before).unwrap();
        assert_eq!(run_one(&hub, SCRIPT), 3);
        assert_eq!(run_one(&hub, SCRIPT), 0);
        hub.read(|read| {
            let connection = ar_tasks::connection::connection(read, Host::Linear)?.unwrap();
            assert_eq!(connection.states["first"].outgoing(Status::Backlog), Some("back"));
            assert_eq!(connection.states["first"].outgoing(Status::ToDo), Some("todo"));
            assert_eq!(connection.states["local"].outgoing(Status::Backlog), None);
            let tasks = ar_tasks::data::load(read)?;
            let kind = |n| tasks.get(TaskId(n)).unwrap().remote_state.clone().unwrap().kind;
            assert_eq!([1, 2, 3].map(kind), [Some("triage".into()), Some("backlog".into()), None]);
            assert_eq!([1, 2, 3].map(|n| tasks.get(TaskId(n)).unwrap().in_triage()), [true, false, false]);
            Ok(())
        })
        .unwrap();
    }
}
