//! A document being written, from its new versions. A ticket's Plan is left out: `ticket planned` says it.

use ar_data::{Entity as _, Refused, Touched, Tx};
use ar_store::automation_events::{DOCUMENT_CHANGED, DOCUMENT_CREATED, DOCUMENT_EVENTS, Event, capitalised, quoted};
use ar_store::automation_pending::{awaited, raise};

use super::{Known, NEWS_FOR, host, ticket_keys, who};
use crate::data::invalid;
use crate::documents::{DocVersion, Document, backlinks, plan_of};
use crate::{Task, Tasks};

/// Raises the events of the new document versions among `touched`, if any automation waits for one.
pub(super) fn observe(tx: &mut Tx<'_>, touched: &[Touched]) -> Result<(), Refused> {
    let mut touched = touched.iter().filter(|touched| touched.kind == DocVersion::KIND).peekable();
    if touched.peek().is_none() || !awaited(&tx.read(), DOCUMENT_EVENTS).map_err(invalid)? {
        return Ok(());
    }
    let people = crate::people::all(&tx.read()).map_err(invalid)?;
    let bots = ar_store::bots::all(&tx.read()).map_err(invalid)?;
    let mut happened = Vec::new();
    for touched in touched {
        if touched.before::<DocVersion>().map_err(invalid)?.is_some() {
            continue;
        }
        let Some(version) = tx.read().get::<DocVersion>(&touched.id).map_err(invalid)? else { continue };
        let key = version.document;
        let Some(document) = tx.read().get::<Document>(&key.key()).map_err(invalid)? else { continue };
        if written(&document, &version) <= tx.now() - NEWS_FOR || plan_of(&tx.read(), key).map_err(invalid)?.is_some() {
            continue;
        }
        let mut linked = backlinks(&tx.read(), key).map_err(invalid)?;
        linked.retain(|task| !task.deleted);
        linked.sort_by_key(|task| task.id);
        let tasks = Tasks::new(linked.first().cloned(), 0);
        let known = Known { tasks: &tasks, people: &people, bots: &bots };
        happened.push(known.document_event(&document, &version, &linked));
    }
    happened.sort_by_key(|event| event.at);
    raise(tx, &happened, tx.now())
}

/// When what `version` of `document` says happened: the first one is its creation, which for a document of a
/// host is before the text it was first seen with.
fn written(document: &Document, version: &DocVersion) -> i64 {
    if version.n == 1 { document.created } else { version.written }
}

impl Known<'_> {
    /// What writing `version` of `document`, which the tickets `linked` link, did.
    fn document_event(&self, document: &Document, version: &DocVersion, linked: &[Task]) -> Event {
        // Someone else may have written in it before it was first seen here.
        let writer = if version.n == 1 { &document.author } else { &version.author };
        let by = capitalised(&self.name(writer));
        let of = format!("{} ({})", document.id, quoted(&document.title));
        let (name, text) = if version.n == 1 {
            (DOCUMENT_CREATED, format!("{by} created {of}."))
        } else {
            (DOCUMENT_CHANGED, format!("{by} wrote version {} of {of}.", version.n))
        };
        Event {
            item: format!("document:{}", document.id),
            text,
            document: Some(document.id.key()),
            ticket_keys: linked.iter().flat_map(ticket_keys).collect(),
            author: Some(who(&document.author)),
            host: Some(host(document.remote.as_ref())),
            title: Some(document.title.clone()),
            url: document.remote.as_ref().and_then(|remote| remote.url.clone()),
            comment: version.note.clone(),
            ..self.event(name, written(document, version), Some(writer), linked.first())
        }
    }
}
