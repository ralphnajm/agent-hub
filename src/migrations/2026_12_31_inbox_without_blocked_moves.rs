//! Takes the entries that only say a ticket moved to Blocked out of the inbox, marked deleted as the operator
//! would: such a move makes no entry any more. What asks them something is another entry, and stays.

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Error, Refused, Tx};
use ar_tasks::inbox::InboxEntry;

pub const SCRIPT: Script = Script { name: "2026_12_31_inbox_without_blocked_moves", run };

const BLOCKED_MOVES: &str = "json_extract(body, '$.what.type') = 'moved'
    AND json_extract(body, '$.what.to') = 'blocked'
    AND json_extract(body, '$.deleted') IS NOT 1";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let entries = run.read(|read| read.filter::<InboxEntry>(BLOCKED_MOVES, &[]))?;
    if entries.is_empty() {
        return Ok(0);
    }
    run.apply(&TakeOut(&entries))?;
    Ok(entries.len())
}

struct TakeOut<'a>(&'a [InboxEntry]);

impl Action for TakeOut<'_> {
    fn name(&self) -> &'static str {
        "inbox.without_blocked_moves"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        for entry in self.0 {
            tx.put(&InboxEntry { deleted: true, ..entry.clone() });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use ar_tasks::inbox::{self, InboxAction, News, Subject, What};
    use ar_tasks::{Status, TaskId};

    use super::*;
    use crate::migrations::run_one;

    #[test]
    fn moves_to_blocked_leave_the_inbox_once_until_theres_news() {
        let hub = Hub::in_memory().unwrap();
        let tell = |id, what| {
            let news = News {
                subject: Subject::Ticket(TaskId(id)),
                what,
                by: None,
                excerpt: "Told".into(),
                private: false,
                place: None,
                at: 50,
            };
            hub.apply(&Actor::App, &InboxAction::Happened(news)).unwrap();
        };
        tell(1, What::Moved { to: Status::Blocked });
        tell(2, What::Moved { to: Status::Blocked });
        hub.apply(&Actor::Operator, &InboxAction::Read(Subject::Ticket(TaskId(2)))).unwrap();
        tell(3, What::Moved { to: Status::Done });
        tell(4, What::Question);
        tell(5, What::PlanReady);
        let listed = || {
            let mut subjects: Vec<_> =
                hub.read(inbox::load).unwrap().entries.iter().map(|entry| entry.subject.to_string()).collect();
            subjects.sort();
            subjects
        };

        assert_eq!(run_one(&hub, SCRIPT), 2);
        assert_eq!(listed(), ["ticket:t3", "ticket:t4", "ticket:t5"]);
        assert_eq!(hub.read(inbox::load).unwrap().unread, 3);
        assert_eq!(hub.read(|read| read.count_where::<InboxEntry>("true", &[])).unwrap(), 5, "no row is removed");
        assert_eq!(run_one(&hub, SCRIPT), 0);

        // News about the ticket brings its entry back, and it stays.
        tell(1, What::Moved { to: Status::Done });
        assert_eq!(run_one(&hub, SCRIPT), 0);
        assert_eq!(listed(), ["ticket:t1", "ticket:t3", "ticket:t4", "ticket:t5"]);
    }
}
