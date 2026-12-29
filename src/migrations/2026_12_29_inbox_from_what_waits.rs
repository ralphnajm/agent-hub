//! Makes the first inbox: entries for what asks the operator something now, all unread and dated when it last
//! changed. Without it the inbox of someone who has used the app would start empty while questions, plans, work
//! in review and pull requests wait on them. A marker keeps what they delete from coming back.

use ar_data::Error;
use ar_data::data_migrations::{Run, Script};
use ar_tasks::inbox::{self, Seed};

pub const SCRIPT: Script = Script { name: "2026_12_29_inbox_from_what_waits", run };

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    if run.read(inbox::seeded)? {
        return Ok(0);
    }
    run.apply(&Seed)?;
    Ok(run.read(inbox::load)?.entries.len())
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use ar_tasks::inbox::{InboxAction, Subject, What};
    use ar_tasks::{Assignee, NewTask, Op, Role, TaskAction, TaskId};

    use super::*;
    use crate::migrations::run_one;

    #[test]
    fn what_waits_on_the_operator_is_there_once_and_stays_deleted() {
        let hub = Hub::in_memory().unwrap();
        let app = || Role::App;
        let new = |title: &str| NewTask { title: title.into(), assignee: Assignee::operator(), ..NewTask::default() };
        for title in ["Only theirs", "Asks them"] {
            hub.apply(&Actor::App, &TaskAction::new(app(), Op::Create(new(title)))).unwrap();
        }
        let text = "Which one, [@You](ar-mention:person/operator)?".to_owned();
        hub.apply(&Actor::App, &TaskAction::new(app(), Op::Comment { id: TaskId(2), text })).unwrap();
        assert_eq!(run_one(&hub, SCRIPT), 1);
        let entry = hub.read(inbox::load).unwrap().entries.remove(0);
        assert_eq!((&entry.subject, &entry.what, entry.unread), (&Subject::Ticket(TaskId(2)), &What::Mentioned, true));
        hub.apply(&Actor::Operator, &InboxAction::Delete(entry.subject)).unwrap();
        assert_eq!(run_one(&hub, SCRIPT), 0);
        assert_eq!(hub.read(inbox::load).unwrap(), inbox::Inbox::default());
        // One that starts with nothing to ask is marked too: what comes later is made as it happens.
        let empty = Hub::in_memory().unwrap();
        assert_eq!(run_one(&empty, SCRIPT), 0);
        assert!(empty.read(inbox::seeded).unwrap());
    }
}
