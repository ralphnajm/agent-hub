//! A project update being posted, from the new row, whether written here or pulled from the project's host.

use ar_data::{Entity as _, Refused, Touched, Tx};
use ar_store::automation_events::{Event, PROJECT_UPDATED, capitalised, quoted};
use ar_store::automation_pending::{awaited, raise};

use super::{Known, NEWS_FOR, host, party};
use crate::data::invalid;
use crate::project_updates::ProjectUpdate;
use crate::projects::Project;
use crate::{Actor, Party, Tasks, ThreadRef};

/// Raises the events of the project updates among `touched` that are new, if any automation waits for one.
pub(super) fn observe(tx: &mut Tx<'_>, touched: &[Touched]) -> Result<(), Refused> {
    let mut touched = touched.iter().filter(|touched| touched.kind == ProjectUpdate::KIND).peekable();
    if touched.peek().is_none() || !awaited(&tx.read(), &[PROJECT_UPDATED]).map_err(invalid)? {
        return Ok(());
    }
    let people = crate::people::all(&tx.read()).map_err(invalid)?;
    let bots = ar_store::bots::all(&tx.read()).map_err(invalid)?;
    let tasks = Tasks::new([], 0);
    let known = Known { tasks: &tasks, people: &people, bots: &bots };
    let mut happened = Vec::new();
    for touched in touched {
        if touched.before::<ProjectUpdate>().map_err(invalid)?.is_some() {
            continue;
        }
        let Some(update) = tx.read().get::<ProjectUpdate>(&touched.id).map_err(invalid)? else { continue };
        if update.deleted.is_some() || update.created <= tx.now() - NEWS_FOR {
            continue;
        }
        let Some(project) = tx.read().get::<Project>(&update.project.key()).map_err(invalid)? else { continue };
        // Who wrote what was pulled is its author; what was posted here may be an agent's, for the user.
        let by = match tx.actor() {
            ar_data::Actor::Operator => Actor::Operator,
            ar_data::Actor::Bot { id } => Actor::Bot { id: id.clone() },
            ar_data::Actor::Agent { thread } => {
                Actor::Agent { thread: ThreadRef { repo: std::path::PathBuf::new(), id: thread.clone() } }
            }
            ar_data::Actor::App | ar_data::Actor::Connector { .. } => actor(&update.author),
        };
        happened.push(known.project_update(&project, &update, &by));
    }
    happened.sort_by_key(|event| event.at);
    raise(tx, &happened, tx.now())
}

fn actor(party: &Party) -> Actor {
    match party {
        Party::Person { .. } if party.is_operator() => Actor::Operator,
        Party::Person { id } => Actor::Person { id: id.clone() },
        Party::Bot { id } => Actor::Bot { id: id.clone() },
    }
}

impl Known<'_> {
    fn project_update(&self, project: &Project, update: &ProjectUpdate, by: &Actor) -> Event {
        let text = format!(
            "{} posted an update on the project {} ({}).",
            capitalised(&self.name(by)),
            quoted(&project.name),
            update.health.label().to_lowercase()
        );
        Event {
            item: format!("project:{}", project.id.key()),
            text,
            project: Some(project.id.key()),
            author: Some(party(&update.author)),
            host: Some(host(project.remote.as_ref())),
            title: Some(project.name.clone()),
            url: update.remote.as_ref().and_then(|remote| remote.url.clone()),
            comment: Some(crate::mentions::plain(update.body.trim())),
            ..self.event(PROJECT_UPDATED, update.created, Some(by), None)
        }
    }
}
