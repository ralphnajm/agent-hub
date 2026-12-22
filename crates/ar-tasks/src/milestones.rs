//! Project milestones, as in Linear: a named step of a project that tickets of the project
//! belong to ([`crate::Task::milestone`]). A milestone of a Linear project is pulled from there
//! and managed there; one of a local project is made, renamed and removed here, from the project's
//! page or through the tools.

use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;

use ar_data::{Action, Entity, Error, Reader, Refused, Tx};
use jiff::civil::Date;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;

use crate::Role;
use crate::data::{acts_as, append_history};
use crate::history::{Change, Entry, Field};
use crate::model::{Task, number, strip_key};
use crate::projects::{self, ProjectId};
use crate::remote::{Host, Remote};

/// A milestone's id: `M-3` as people and agents write it, stored as [`Self::key`], `m3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MilestoneId(pub u64);

impl MilestoneId {
    /// What comes before the number where it's shown: `M-3`.
    pub const PREFIX: &str = "M-";

    /// How the store keys it, and what tickets say of it: `m3`.
    pub fn key(self) -> String {
        format!("m{}", self.0)
    }

    /// The milestone a word of text names: `M-3` in any case, or `m3`; not a bare number.
    pub fn named(word: &str) -> Option<Self> {
        let word = word.trim();
        let digits = strip_key(word, Self::PREFIX).or_else(|| word.strip_prefix(['m', 'M']))?;
        number(digits).filter(|number| *number > 0).map(Self)
    }
}

impl fmt::Display for MilestoneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", Self::PREFIX, self.0)
    }
}

impl FromStr for MilestoneId {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        Self::named(text).ok_or_else(|| format!("{text} isn't a milestone id, such as M-3"))
    }
}

impl Serialize for MilestoneId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.key())
    }
}

impl<'de> Deserialize<'de> for MilestoneId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

/// A date stored as `2027-01-15`.
mod dates {
    use super::{Date, Deserialize, Deserializer, Serializer};

    #[allow(clippy::ref_option, clippy::trivially_copy_pass_by_ref)]
    pub fn serialize<S: Serializer>(date: &Option<Date>, serializer: S) -> Result<S::Ok, S::Error> {
        match date {
            Some(date) => serializer.collect_str(date),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Date>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|text| text.parse().map_err(serde::de::Error::custom))
            .transpose()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectMilestone {
    pub id: MilestoneId,
    pub project: ProjectId,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "dates")]
    pub target: Option<Date>,
    /// Where it stands among its project's milestones, lowest first.
    #[serde(default)]
    pub sort_order: f64,
    /// Unix seconds.
    pub created: i64,
    pub updated: i64,
    /// Removed: hidden from the pickers; kept so what pointed at it can be told.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// Its identity on its project's host; none for a milestone of a local project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<Remote>,
}

impl Entity for ProjectMilestone {
    const KIND: &'static str = "project_milestone";

    fn id(&self) -> String {
        self.id.key()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Counter {
    next: u64,
}

impl Default for Counter {
    fn default() -> Self {
        Self { next: 1 }
    }
}

impl Entity for Counter {
    const KIND: &'static str = "milestone_counter";

    fn id(&self) -> String {
        "next".into()
    }
}

/// The kinds a view of the milestones follows.
pub const KINDS: &[&str] = &[ProjectMilestone::KIND, Counter::KIND];

#[derive(Debug)]
pub enum Op {
    Create {
        project: ProjectId,
        name: String,
        target: Option<Date>,
    },
    Rename {
        id: MilestoneId,
        name: String,
    },
    /// Archives it and takes it out of its tickets.
    Remove(MilestoneId),
}

/// A change to the milestones of a local project, for `role`, which the action's actor must be.
#[derive(Debug)]
pub struct MilestoneAction {
    role: Role,
    op: Op,
    done: Mutex<Option<MilestoneId>>,
}

impl MilestoneAction {
    pub fn new(role: Role, op: Op) -> Self {
        Self { role, op, done: Mutex::new(None) }
    }

    /// The milestone it made, renamed or removed, once committed.
    pub fn take(&self) -> Option<MilestoneId> {
        self.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }
}

impl Action for MilestoneAction {
    fn name(&self) -> &'static str {
        match self.op {
            Op::Create { .. } => "milestone.create",
            Op::Rename { .. } => "milestone.rename",
            Op::Remove(_) => "milestone.remove",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !acts_as(tx.actor(), &self.role) {
            return Err(Refused::NotAllowed("The milestone action must use the caller's role".into()));
        }
        let id = match &self.op {
            Op::Create { project, name, target } => create(tx, *project, name, *target)?,
            Op::Rename { id, name } => rename(tx, *id, name)?,
            Op::Remove(id) => remove(tx, &self.role, *id)?,
        };
        *self.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
        Ok(())
    }
}

fn invalid(err: impl fmt::Display) -> Refused {
    Refused::Invalid(err.to_string())
}

/// Refuses a change to a milestone of a project that's on a host: it's managed there.
fn local_only(project: &projects::Project) -> Result<(), Refused> {
    match &project.remote {
        Some(remote) => {
            Err(Refused::NotAllowed(format!("Manage milestones of {} in {}", project.id, remote.host.label())))
        }
        None => Ok(()),
    }
}

/// `name` trimmed, if it's given and no other milestone of the project has it (any case).
fn checked_name(
    read: &Reader<'_>,
    project: ProjectId,
    name: &str,
    own: Option<MilestoneId>,
) -> Result<String, Refused> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Refused::Invalid("A milestone needs a name".into()));
    }
    let taken = milestones(read, project)
        .map_err(invalid)?
        .into_iter()
        .any(|other| Some(other.id) != own && other.name.to_lowercase() == name.to_lowercase());
    if taken {
        return Err(Refused::Invalid(format!("{project} already has a milestone named {name}")));
    }
    Ok(name.to_owned())
}

fn next_id(tx: &mut Tx<'_>) -> Result<MilestoneId, Refused> {
    let mut counter: Counter = tx.read().get("next").map_err(invalid)?.unwrap_or_default();
    let id = MilestoneId(counter.next);
    counter.next = counter.next.checked_add(1).ok_or_else(|| Refused::Invalid("Number limit reached".into()))?;
    tx.put(&counter);
    Ok(id)
}

/// The id a milestone pulled from a host gets.
pub(crate) fn new_id(tx: &mut Tx<'_>) -> Result<MilestoneId, Refused> {
    next_id(tx)
}

fn create(tx: &mut Tx<'_>, project: ProjectId, name: &str, target: Option<Date>) -> Result<MilestoneId, Refused> {
    let found = projects::require(&tx.read(), project)?;
    local_only(&found)?;
    let name = checked_name(&tx.read(), project, name, None)?;
    let order = milestones(&tx.read(), project).map_err(invalid)?.last().map_or(0.0, |last| last.sort_order + 1.0);
    let id = next_id(tx)?;
    let now = tx.now();
    tx.put(&ProjectMilestone {
        id,
        project,
        name,
        description: String::new(),
        target,
        sort_order: order,
        created: now,
        updated: now,
        archived: false,
        remote: None,
    });
    Ok(id)
}

fn rename(tx: &mut Tx<'_>, id: MilestoneId, name: &str) -> Result<MilestoneId, Refused> {
    let mut found = require(&tx.read(), id)?;
    local_only(&projects::require(&tx.read(), found.project)?)?;
    let name = checked_name(&tx.read(), found.project, name, Some(id))?;
    if name != found.name {
        found.name = name;
        found.updated = tx.now();
        tx.put(&found);
    }
    Ok(id)
}

fn remove(tx: &mut Tx<'_>, role: &Role, id: MilestoneId) -> Result<MilestoneId, Refused> {
    let mut found = require(&tx.read(), id)?;
    local_only(&projects::require(&tx.read(), found.project)?)?;
    found.archived = true;
    found.updated = tx.now();
    tx.put(&found);
    clear_from_tickets(tx, id, &role.actor(), false)?;
    Ok(id)
}

/// Takes milestone `id` out of the tickets in it, with a history entry each, by `actor`.
pub(crate) fn clear_from_tickets(
    tx: &mut Tx<'_>,
    id: MilestoneId,
    actor: &crate::Actor,
    by_host: bool,
) -> Result<(), Refused> {
    let tickets = tx.read().filter::<Task>("json_extract(body, '$.milestone') = ?2", &[&id.key()]).map_err(invalid)?;
    for mut task in tickets {
        task.milestone = None;
        task.updated = tx.now();
        tx.put(&task);
        let change = Change::Set { field: Field::Milestone, from: json!(id), to: json!(null) };
        let actor = match (by_host, task.remote.as_ref()) {
            (true, Some(remote)) => crate::Actor::Host { host: remote.host },
            _ => actor.clone(),
        };
        append_history(tx, task.id, &[Entry { at: tx.now(), actor, change }])?;
    }
    Ok(())
}

/// Milestone `id`, if it's kept (an archived one too).
pub fn milestone(read: &Reader<'_>, id: MilestoneId) -> Result<Option<ProjectMilestone>, Error> {
    read.get(&id.key())
}

fn require(read: &Reader<'_>, id: MilestoneId) -> Result<ProjectMilestone, Refused> {
    milestone(read, id)
        .map_err(invalid)?
        .filter(|found| !found.archived)
        .ok_or_else(|| Refused::NotFound(format!("No milestone {id}")))
}

/// The milestone that is `id` of `host`, by the index on remote ids.
pub fn by_remote(read: &Reader<'_>, host: Host, id: &str) -> Result<Option<ProjectMilestone>, Error> {
    let found = read.filter::<ProjectMilestone>(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.remote.id') = ?3",
        &[&host.key(), &id],
    )?;
    Ok(found.into_iter().next())
}

/// The milestones of `project`, not removed, in order.
pub fn milestones(read: &Reader<'_>, project: ProjectId) -> Result<Vec<ProjectMilestone>, Error> {
    let mut found = read.filter::<ProjectMilestone>(
        "json_extract(body, '$.project') = ?2 AND json_extract(body, '$.archived') IS NOT 1",
        &[&project.key()],
    )?;
    sort(&mut found);
    Ok(found)
}

/// By their order in the project, then by name.
pub fn sort(milestones: &mut [ProjectMilestone]) {
    milestones.sort_by(|a, b| {
        a.sort_order
            .total_cmp(&b.sort_order)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then(a.id.cmp(&b.id))
    });
}

/// How many open tickets are in `id`.
pub fn open_tickets(read: &Reader<'_>, id: MilestoneId) -> Result<usize, Error> {
    let found = read.filter::<Task>(
        "json_extract(body, '$.milestone') = ?2 AND json_extract(body, '$.deleted') IS NOT 1",
        &[&id.key()],
    )?;
    Ok(found.iter().filter(|task| task.is_open()).count())
}

/// The milestone of `project` a tool's argument names: its id (`M-3`) or its name, in any case.
pub fn resolve(read: &Reader<'_>, project: ProjectId, text: &str) -> Result<MilestoneId, String> {
    let text = text.trim();
    let all = milestones(read, project).map_err(|err| err.to_string())?;
    if let Some(id) = MilestoneId::named(text)
        && let Some(found) = all.iter().find(|found| found.id == id)
    {
        return Ok(found.id);
    }
    let lower = text.to_lowercase();
    if let Some(found) = all.iter().find(|found| found.name.to_lowercase() == lower) {
        return Ok(found.id);
    }
    let of = projects::project(read, project)
        .ok()
        .flatten()
        .map_or_else(|| project.to_string(), |found| format!("{} ({})", found.id, found.name));
    let names: Vec<&str> = all.iter().map(|found| found.name.as_str()).collect();
    if names.is_empty() {
        Err(format!("No milestone {text:?} in {of}: it has none"))
    } else {
        Err(format!("No milestone {text:?} in {of}; its milestones are {}", names.join(", ")))
    }
}

#[cfg(test)]
mod tests;
