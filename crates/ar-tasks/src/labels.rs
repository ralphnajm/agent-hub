//! Ticket labels, as in Linear: a name and a colour a ticket can carry any number of
//! ([`crate::Task::labels`]). A label pulled from Linear belongs to a team or to the whole
//! workspace and is managed there; a local one is made by naming it where labels are picked.
//! A local ticket can carry either; a Linear ticket is given only its team's and the
//! workspace's.

use std::fmt;
use std::sync::Mutex;

use ar_data::{Action, Entity, Error, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};

use crate::Role;
use crate::data::{acts_as, invalid};
use crate::remote::{Host, Remote};

/// A label's id: `l3` for a local one, the host's own id for a hosted one, so a ticket can
/// carry a label before the pull that brings its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LabelId(pub String);

impl LabelId {
    /// Whether it's a label made here, which no host knows.
    pub fn is_local(&self) -> bool {
        self.0.strip_prefix('l').is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
    }
}

impl fmt::Display for LabelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    pub id: LabelId,
    pub name: String,
    /// `#eb5757`.
    pub color: String,
    /// Removed or retired on its host: tickets that have it show it, but it isn't offered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// Its identity on its host; its `scope` is its team, none for one of the whole workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<Remote>,
}

impl Entity for Label {
    const KIND: &'static str = "label";

    fn id(&self) -> String {
        self.id.0.clone()
    }
}

impl Label {
    /// Whether Linear's `connection` takes it on a ticket of `team`.
    pub fn fits(&self, connection: &str, team: Option<&str>) -> bool {
        self.remote.as_ref().is_some_and(|remote| {
            remote.host == Host::Linear
                && remote.connection == connection
                && remote.scope.as_deref().is_none_or(|scope| Some(scope) == team)
        })
    }

    /// Whether it's `name`, in any case.
    pub fn is_named(&self, name: &str) -> bool {
        self.name.to_lowercase() == name.trim().to_lowercase()
    }

    /// Which of several labels of one name stands for it: a local one, then the workspace's.
    fn rank(&self) -> (u8, &LabelId) {
        let rank = match &self.remote {
            None => 0,
            Some(remote) if remote.scope.is_none() => 1,
            Some(_) => 2,
        };
        (rank, &self.id)
    }
}

/// Every label, by name.
pub fn all(read: &Reader<'_>) -> Result<Vec<Label>, Error> {
    let mut found = read.all::<Label>()?;
    sort(&mut found);
    Ok(found)
}

pub fn sort(labels: &mut [Label]) {
    labels.sort_by(|a, b| (a.name.to_lowercase(), &a.id).cmp(&(b.name.to_lowercase(), &b.id)));
}

/// The labels of `ids` that are known, by name.
pub fn of<'a>(labels: &'a [Label], ids: &[LabelId]) -> Vec<&'a Label> {
    labels.iter().filter(|label| ids.contains(&label.id)).collect()
}

/// The labels a ticket is offered, one a name, by name: those of its team and the workspace
/// on a Linear ticket (`remote`), and any on a local one.
pub fn offered<'a>(labels: &'a [Label], remote: Option<&Remote>) -> Vec<&'a Label> {
    let mut found: Vec<&Label> = labels
        .iter()
        .filter(|label| !label.archived)
        .filter(|label| {
            remote
                .filter(|remote| remote.host == Host::Linear)
                .is_none_or(|remote| label.fits(&remote.connection, remote.scope.as_deref()))
        })
        .collect();
    found.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.rank().cmp(&b.rank())));
    found.dedup_by(|later, first| later.name.to_lowercase() == first.name.to_lowercase());
    found
}

/// What a ticket moving to `team` of Linear's `connection` carries: each label Linear doesn't
/// take there becomes the one of that name it does, or stays here as it was.
pub fn for_team(labels: &[Label], ids: &[LabelId], connection: &str, team: &str) -> Vec<LabelId> {
    let mut found = Vec::new();
    for id in ids {
        let same =
            labels.iter().find(|label| label.id == *id).filter(|label| !label.fits(connection, Some(team))).and_then(
                |label| {
                    labels
                        .iter()
                        .filter(|other| !other.archived && other.fits(connection, Some(team)))
                        .find(|other| other.is_named(&label.name))
                },
            );
        let id = same.map_or_else(|| id.clone(), |label| label.id.clone());
        if !found.contains(&id) {
            found.push(id);
        }
    }
    found
}

/// The label `name` says for a ticket that is on `remote` and carries `has`: one it has
/// already, else one it's offered.
pub fn named<'a>(labels: &'a [Label], name: &str, remote: Option<&Remote>, has: &[LabelId]) -> Option<&'a Label> {
    let mine = of(labels, has).into_iter().find(|label| label.is_named(name));
    mine.or_else(|| offered(labels, remote).into_iter().find(|label| label.is_named(name)))
}

/// What a change of a ticket's labels did, in words, from what its history keeps.
pub fn changed(labels: &[Label], from: &serde_json::Value, to: &serde_json::Value) -> String {
    let ids = |value: &serde_json::Value| serde_json::from_value::<Vec<LabelId>>(value.clone()).unwrap_or_default();
    let (from, to) = (ids(from), ids(to));
    let names = |of: &[LabelId], but: &[LabelId]| -> Vec<&str> {
        of.iter()
            .filter(|id| !but.contains(id))
            .filter_map(|id| labels.iter().find(|label| label.id == *id))
            .map(|label| label.name.as_str())
            .collect()
    };
    let said = |verb: &str, names: Vec<&str>| {
        let noun = if names.len() == 1 { "label" } else { "labels" };
        (!names.is_empty()).then(|| format!("{verb} the {noun} {}", names.join(", ")))
    };
    let parts = [said("added", names(&to, &from)), said("removed", names(&from, &to))];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    if parts.is_empty() { "changed the labels".into() } else { parts.join(" and ") }
}

/// The colours a label made here gets one of, by its name.
const COLORS: [&str; 8] = ["#5e6ad2", "#26b5ce", "#4cb782", "#f2c94c", "#f2994a", "#eb5757", "#bb87fc", "#95a2b3"];

fn color_for(name: &str) -> &'static str {
    let sum: usize = name.to_lowercase().bytes().map(usize::from).sum();
    COLORS[sum % COLORS.len()]
}

/// The longest name a label takes, in characters.
pub const NAME_LIMIT: usize = 80;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Counter {
    next: u64,
}

impl Entity for Counter {
    const KIND: &'static str = "label_counter";

    fn id(&self) -> String {
        "next".into()
    }
}

/// Makes a local label named `name` for `role`, which the action's actor must be; one of
/// that name already made here is the one.
#[derive(Debug)]
pub struct CreateLabel {
    role: Role,
    name: String,
    done: Mutex<Option<LabelId>>,
}

impl CreateLabel {
    pub fn new(role: Role, name: impl Into<String>) -> Self {
        Self { role, name: name.into(), done: Mutex::new(None) }
    }

    /// The label, once committed.
    pub fn take(&self) -> Option<LabelId> {
        self.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }
}

impl Action for CreateLabel {
    fn name(&self) -> &'static str {
        "label.create"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !acts_as(tx.actor(), &self.role) {
            return Err(Refused::NotAllowed("The label action must use the caller's role".into()));
        }
        let name = self.name.trim();
        if name.is_empty() {
            return Err(Refused::Invalid("A label needs a name".into()));
        }
        if name.chars().count() > NAME_LIMIT {
            return Err(Refused::Invalid(format!("A label's name is at most {NAME_LIMIT} characters")));
        }
        let labels = tx.read().all::<Label>().map_err(invalid)?;
        let id = if let Some(known) = labels.iter().find(|label| label.remote.is_none() && label.is_named(name)) {
            known.id.clone()
        } else {
            let next = tx.read().get::<Counter>("next").map_err(invalid)?.map_or(1, |counter| counter.next);
            tx.put(&Counter { next: next + 1 });
            let id = LabelId(format!("l{next}"));
            let color = color_for(name).to_owned();
            tx.put(&Label { id: id.clone(), name: name.to_owned(), color, archived: false, remote: None });
            id
        };
        *self.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `scope`: none for a local label, else its team (empty for the workspace).
    fn label(id: &str, name: &str, scope: Option<&str>) -> Label {
        let remote = scope.map(|scope| Remote {
            id: Some(id.to_owned()),
            scope: (!scope.is_empty()).then(|| scope.to_owned()),
            ..Remote::new(Host::Linear, "linear")
        });
        Label { id: LabelId(id.to_owned()), name: name.to_owned(), color: "#000000".into(), archived: false, remote }
    }

    fn ids(found: &[&Label]) -> Vec<String> {
        found.iter().map(|label| label.id.0.clone()).collect()
    }

    fn labels() -> Vec<Label> {
        vec![
            label("team-bug", "Bug", Some("ww")),
            label("l1", "bug", None),
            label("wide", "Design", Some("")),
            label("ops-only", "Ops", Some("ops")),
            label("l2", "Mine", None),
        ]
    }

    #[test]
    fn a_linear_ticket_is_offered_its_teams_and_the_workspaces_and_a_local_one_each_name_once() {
        let labels = labels();
        let remote = Remote { scope: Some("ww".into()), ..Remote::new(Host::Linear, "linear") };
        assert_eq!(ids(&offered(&labels, Some(&remote))), ["team-bug", "wide"]);
        assert_eq!(ids(&offered(&labels, None)), ["l1", "wide", "l2", "ops-only"]);
    }

    #[test]
    fn a_move_to_a_team_takes_its_labels_of_the_same_name_and_keeps_the_rest() {
        let carried = ["l1", "l2", "ops-only"].map(|id| LabelId(id.to_owned()));
        let moved = for_team(&labels(), &carried, "linear", "ww");
        assert_eq!(moved, ["team-bug", "l2", "ops-only"].map(|id| LabelId(id.to_owned())));
        assert!(LabelId("l12".into()).is_local() && !LabelId("label-bug".into()).is_local());
    }
}
