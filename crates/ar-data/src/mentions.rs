//! Finding text in whatever the data layer keeps, without knowing the shapes
//! it's kept in: what a sweep of the app's own files asks before it removes
//! one (does anything name it?), so a kind added later counts by itself.

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::Reader;
use crate::hub::{Error, last_seq};

/// What a search leaves out.
#[derive(Debug, Clone, Copy, Default)]
pub struct Except<'a> {
    /// The kinds, of entities and of sequences.
    pub kinds: &'a [&'a str],
    /// The items of a sequence of this kind whose `type` is this, such as a conversation's tool calls.
    pub items: Option<(&'a str, &'a str)>,
}

impl Reader<'_> {
    /// Has `visit` see the body of every entity and sequence item that holds
    /// `text`. Since the last commit `since`, only those of the entities and
    /// sequences written after it. The last commit this covers, to go on from:
    /// one made meanwhile is seen again rather than missed.
    pub fn bodies_with(
        &self,
        text: &str,
        except: Except<'_>,
        since: Option<i64>,
        mut visit: impl FnMut(&str),
    ) -> Result<i64, Error> {
        let seq = last_seq(self.conn)?;
        for table in [Table::Entities, Table::Sequences] {
            for kind in table.kinds(self.conn)? {
                if except.kinds.contains(&kind.as_str()) {
                    continue;
                }
                let left_out = except.items.filter(|(of, _)| *of == kind).map(|(_, item)| item);
                match since {
                    None => table.visit(self.conn, &kind, None, text, left_out, &mut visit)?,
                    Some(since) => {
                        for id in changed(self.conn, &kind, since)? {
                            table.visit(self.conn, &kind, Some(&id), text, left_out, &mut visit)?;
                        }
                    }
                }
            }
        }
        Ok(seq)
    }
}

#[derive(Clone, Copy)]
enum Table {
    Entities,
    Sequences,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Self::Entities => "entities",
            Self::Sequences => "sequences",
        }
    }

    /// What its changes are logged under.
    fn id(self) -> &'static str {
        match self {
            Self::Entities => "id",
            Self::Sequences => "owner",
        }
    }

    /// The kinds it has rows of, a lookup each rather than a read of the table.
    fn kinds(self, conn: &Connection) -> Result<Vec<String>, Error> {
        let mut next = conn.prepare(&format!("SELECT min(kind) FROM {} WHERE kind > ?1", self.name()))?;
        let mut kinds: Vec<String> = Vec::new();
        loop {
            let after = kinds.last().map_or("", String::as_str);
            let kind: Option<String> = next.query_row([after], |row| row.get(0)).optional()?.flatten();
            let Some(kind) = kind else { return Ok(kinds) };
            kinds.push(kind);
        }
    }

    fn visit(
        self,
        conn: &Connection,
        kind: &str,
        id: Option<&str>,
        text: &str,
        left_out: Option<&str>,
        visit: &mut impl FnMut(&str),
    ) -> Result<(), Error> {
        // With an id, its rows alone, through the primary key. `instr` comes first: it's far
        // cheaper than reading the JSON.
        let one = if id.is_some() { format!("{} = ?2", self.id()) } else { "?2 IS NULL".to_owned() };
        let mut statement = conn.prepare_cached(&format!(
            "SELECT body FROM {} WHERE kind = ?1 AND {one} AND instr(body, ?3) > 0
             AND (?4 IS NULL OR json_extract(body, '$.type') IS NOT ?4)",
            self.name(),
        ))?;
        let mut rows = statement.query(params![kind, id, text, left_out])?;
        while let Some(row) = rows.next()? {
            visit(row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?);
        }
        Ok(())
    }
}

/// The ids of `kind` written after commit `since`.
fn changed(conn: &Connection, kind: &str, since: i64) -> Result<Vec<String>, Error> {
    let mut statement = conn.prepare_cached("SELECT DISTINCT id FROM changes WHERE seq > ?1 AND kind = ?2")?;
    let ids = statement.query_map(params![since, kind], |row| row.get(0))?;
    Ok(ids.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use ar_agents::transcript::Item;
    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::{Action, Actor, Entity, Hub, Refused, Tx};

    #[derive(Serialize, Deserialize)]
    struct Note(String, String);

    impl Entity for Note {
        const KIND: &'static str = "note";
        fn id(&self) -> String {
            self.0.clone()
        }
    }

    struct Say(&'static str, &'static str);

    impl Action for Say {
        fn name(&self) -> &'static str {
            "test.say"
        }
        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            tx.put(&Note(self.0.into(), self.1.into()));
            let item = |kind: &str| -> Item {
                serde_json::from_value(serde_json::json!({
                    "type": kind, "text": self.1, "id": "1", "name": "Bash", "kind": "run",
                    "summary": self.1, "status": "done",
                }))
                .unwrap()
            };
            tx.put_at(self.0, 0, &item("agent"));
            tx.put_at(self.0, 1, &item("tool"));
            Ok(())
        }
    }

    const EXCEPT: Except<'static> = Except { kinds: &[], items: Some(("transcript_item", "tool")) };

    fn found(hub: &Hub, except: Except<'_>, since: Option<i64>) -> (i64, usize) {
        let mut found = 0;
        let seq = hub.read(|read| read.bodies_with("needle", except, since, |_| found += 1)).unwrap();
        (seq, found)
    }

    #[test]
    fn text_is_found_in_entities_and_items_but_those_left_out() {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Say("a", "a needle here")).unwrap();
        hub.apply(&Actor::App, &Say("b", "nothing")).unwrap();
        assert_eq!(found(&hub, Except::default(), None).1, 3);
        assert_eq!(found(&hub, EXCEPT, None).1, 2, "not the tool call");
        assert_eq!(found(&hub, Except { kinds: &["note"], ..EXCEPT }, None).1, 1);
    }

    #[test]
    fn a_later_search_reads_only_what_was_written_since() {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Say("a", "a needle here")).unwrap();
        let (seq, _) = found(&hub, EXCEPT, None);
        assert_eq!(found(&hub, EXCEPT, Some(seq)), (seq, 0));
        hub.apply(&Actor::App, &Say("b", "another needle")).unwrap();
        assert_eq!(found(&hub, EXCEPT, Some(seq)), (seq + 1, 2));
    }
}
