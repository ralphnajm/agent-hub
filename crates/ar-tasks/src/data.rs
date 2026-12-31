//! The tasks in the data layer (`hub.db`): each task an entity, each history
//! entry an entity, each pull request an entity, and the numbers the next task
//! and review get. Every change runs as a [`TaskAction`]: it loads the tasks
//! and reviews in its transaction, applies its [`Op`] with the same rules and
//! permission checks as in memory, and writes the tasks and reviews it
//! changed with the tasks' new history, all at once or not at all.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use ar_data::{Action, Entity, Error, Reader, Refused as DataRefused, Tx};
use ar_store::thread_data::{StoredThread, repo_key};

use crate::documents::{self, DocVersion};
use crate::history::{Change, Entry};
use crate::model::{Status, Task, TaskId};
use crate::permissions::Role;
use crate::plan::{Plan, PlanRecord};
use crate::pull_request::{PullRequest, PullRequestId};
use crate::query::{AssigneeFilter, Filter};
use crate::tasks::{Applied, Op, Refused, Tasks};

impl Entity for Task {
    const KIND: &'static str = "task";
    fn id(&self) -> String {
        self.id.key()
    }
}

/// One entry of a task's history, numbered in its task's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub task: TaskId,
    pub n: u64,
    #[serde(flatten)]
    pub entry: Entry,
}

impl Entity for HistoryEntry {
    const KIND: &'static str = "task_entry";
    fn id(&self) -> String {
        Self::key(self.task, self.n)
    }
}

impl HistoryEntry {
    /// The id of entry `n` of `task`'s history, zero-padded, so the ids sort in the task's order.
    pub fn key(task: TaskId, n: u64) -> String {
        format!("{}.{n:08}", task.key())
    }
}

/// The number the next task gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counter {
    pub next: u64,
}

impl Entity for Counter {
    const KIND: &'static str = "task_counter";
    fn id(&self) -> String {
        "next".into()
    }
}

impl Entity for PullRequest {
    const KIND: &'static str = "review";
    fn id(&self) -> String {
        self.id.key()
    }
}

/// The number the next review gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestCounter {
    pub next: u64,
}

impl Entity for PullRequestCounter {
    const KIND: &'static str = "review_counter";
    fn id(&self) -> String {
        "next".into()
    }
}

/// What a ticket keeps of its Plan; the text is in its document.
impl Entity for PlanRecord {
    const KIND: &'static str = "task_plan";
    fn id(&self) -> String {
        self.task.key()
    }
}

/// The kinds a view of the tasks follows: their reviews, Plans (and the documents they're
/// written in) and the people they're for too.
pub const KINDS: &[&str] = &[
    Task::KIND,
    Counter::KIND,
    PullRequest::KIND,
    PullRequestCounter::KIND,
    PlanRecord::KIND,
    DocVersion::KIND,
    crate::people::Person::KIND,
    crate::projects::Project::KIND,
    crate::project_updates::ProjectUpdate::KIND,
    crate::milestones::ProjectMilestone::KIND,
    crate::labels::Label::KIND,
    crate::hosted::files::HostedFile::KIND,
];

/// Every task (the deleted ones too, for restoring) and every review, and
/// the numbers the next of each get.
pub fn load(read: &Reader<'_>) -> Result<Tasks, Error> {
    let next = read.get::<Counter>("next")?.map_or(1, |counter| counter.next);
    let next_review = read.get::<PullRequestCounter>("next")?.map_or(1, |counter| counter.next);
    let mut plans = Vec::new();
    for record in read.all::<PlanRecord>()? {
        plans.push(Plan::from_record(&record, documents::versions(read, record.document)?));
    }
    let projects = read.all::<crate::projects::Project>()?.into_iter().filter(|project| !project.archived);
    let milestones = read
        .all::<crate::milestones::ProjectMilestone>()?
        .into_iter()
        .filter(|milestone| !milestone.archived)
        .map(|milestone| (milestone.id, milestone.project));
    Ok(Tasks::new(read.all::<Task>()?, next)
        .with_milestones(milestones)
        .with_labels(crate::labels::all(read)?)
        .with_former(crate::people::Former::read(read)?)
        .with_reviews(read.all::<PullRequest>()?, next_review)
        .with_plans(plans)
        .with_projects(projects.map(|project| project.id))
        .with_hosted_files(crate::hosted::files::HostedFiles::read(read)?))
}

/// Review `id`, if it's kept.
pub fn review(read: &Reader<'_>, id: PullRequestId) -> Result<Option<PullRequest>, Error> {
    read.get::<PullRequest>(&id.key())
}

/// Everything that happened to `id`, oldest first.
pub fn history(read: &Reader<'_>, id: TaskId) -> Result<Vec<Entry>, Error> {
    Ok(history_rows(read, id)?.into_iter().map(|row| row.entry).collect())
}

/// The tickets each thread worked on or planned, by the thread's id: when each
/// was closed, or none for one that's open. A worker that was replaced counts,
/// from the ticket's history; a thread attached for context doesn't.
pub fn work_by_thread(read: &Reader<'_>) -> Result<HashMap<String, Vec<Option<i64>>>, Error> {
    let tasks: HashMap<TaskId, Task> = read.all::<Task>()?.into_iter().map(|task| (task.id, task)).collect();
    let mut threads: BTreeSet<(String, TaskId)> = BTreeSet::new();
    for task in tasks.values() {
        let working = [&task.threads.executing, &task.threads.planner].into_iter().flatten();
        threads.extend(working.map(|thread| (thread.id.clone(), task.id)));
    }
    let mut moved: HashMap<TaskId, i64> = HashMap::new();
    let entries =
        read.filter::<HistoryEntry>("json_extract(body, '$.change.type') IN ('linked', 'started', 'status')", &[])?;
    for HistoryEntry { task, entry, .. } in entries {
        match entry.change {
            Change::Linked { thread, executing: true } | Change::Started { thread } => {
                threads.insert((thread.id, task));
            }
            Change::Status { .. } => {
                let last = moved.entry(task).or_default();
                *last = entry.at.max(*last);
            }
            _ => {}
        }
    }
    let mut work: HashMap<String, Vec<Option<i64>>> = HashMap::new();
    for (thread, id) in threads {
        // One that's gone for good says nothing of when: as if open. One closed without a
        // status change on record counts from its last change of any kind.
        let closed = tasks
            .get(&id)
            .filter(|task| !task.status.is_open())
            .map(|task| moved.get(&id).copied().unwrap_or(task.updated));
        work.entry(thread).or_default().push(closed);
    }
    Ok(work)
}

/// `entries` as the whole history of `task`.
#[cfg(test)]
pub(crate) fn rows_of(task: TaskId, entries: &[Entry]) -> Vec<HistoryEntry> {
    (1..).zip(entries).map(|(n, entry)| HistoryEntry { task, n, entry: entry.clone() }).collect()
}

/// The history with stable entry numbers for addressing a comment.
pub fn history_rows(read: &Reader<'_>, id: TaskId) -> Result<Vec<HistoryEntry>, Error> {
    let task = id.key();
    read.filter("json_extract(body, '$.task') = ?2", &[&task])
}

/// The tasks the board shows at `now`: open ones, and those closed in the
/// last two weeks (see [`crate::query::BOARD_KEEPS_CLOSED`]), not deleted.
pub fn board(read: &Reader<'_>, now: i64) -> Result<Vec<Task>, Error> {
    let since = now - crate::query::BOARD_KEEPS_CLOSED;
    read.filter::<Task>(
        "json_extract(body, '$.deleted') IS NOT 1
         AND (json_extract(body, '$.status') NOT IN ('done', 'cancelled') OR json_extract(body, '$.updated') >= ?2)",
        &[&since],
    )
}

/// The tasks `role` sees that match `filter`, as [`Tasks::list`] sorts them:
/// what the indexes answer (repo, status, parent, kind of assignee) is
/// asked of the database, the rest checked here.
pub fn select(read: &Reader<'_>, filter: &Filter) -> Result<Vec<Task>, Error> {
    let mut conditions = vec!["json_extract(body, '$.deleted') IS NOT 1".to_owned()];
    // Every value is text; `?1` is the kind.
    let mut values: Vec<String> = Vec::new();
    let place = |value: String, values: &mut Vec<String>| {
        values.push(value);
        format!("?{}", values.len() + 1)
    };
    match &filter.repo {
        Some(Some(repo)) => {
            let at = place(repo.to_string_lossy().into_owned(), &mut values);
            conditions.push(format!("json_extract(body, '$.repo') = {at}"));
        }
        Some(None) => conditions.push("json_extract(body, '$.repo') IS NULL".into()),
        None => {}
    }
    if !filter.statuses.is_empty() {
        // Tasks not written since the rename are still `in_progress`.
        let written = filter.statuses.iter().flat_map(|status| match status {
            Status::InDevelopment => vec![status_name(*status), "in_progress".to_owned()],
            other => vec![status_name(*other)],
        });
        let names: Vec<String> = written.map(|name| place(name, &mut values)).collect();
        conditions.push(format!("json_extract(body, '$.status') IN ({})", names.join(", ")));
    }
    match filter.project {
        Some(Some(project)) => {
            let at = place(project.key(), &mut values);
            conditions.push(format!("json_extract(body, '$.project') = {at}"));
        }
        Some(None) => conditions.push("json_extract(body, '$.project') IS NULL".into()),
        None => {}
    }
    if let Some(parent) = filter.parent {
        let at = place(parent.key(), &mut values);
        conditions.push(format!("json_extract(body, '$.parent') = {at}"));
    }
    if let Some(assignee) = &filter.assignee {
        let kind = match assignee {
            AssigneeFilter::Unassigned => Some("unassigned"),
            AssigneeFilter::Operator => Some("person"),
            AssigneeFilter::Bot(_) => Some("bot"),
            AssigneeFilter::Agent(_) => None,
        };
        if let Some(kind) = kind {
            let at = place(kind.to_owned(), &mut values);
            // A hosted ticket handed to a bot has its delegate there.
            let delegated = if kind == "bot" { " OR json_extract(body, '$.delegate.type') = 'bot'" } else { "" };
            conditions.push(format!("(json_extract(body, '$.assignee.type') = {at}{delegated})"));
        }
    }
    let values: Vec<&dyn ar_data::ToSql> = values.iter().map(|value| value as &dyn ar_data::ToSql).collect();
    let found = read.filter::<Task>(&conditions.join(" AND "), &values)?;
    let mut tasks: Vec<&Task> = found.iter().filter(|task| filter.matches(task)).collect();
    crate::query::sort(&mut tasks);
    Ok(tasks.into_iter().cloned().collect())
}

/// A status as the tasks are written: `in_development`.
fn status_name(status: Status) -> String {
    serde_json::to_value(status).ok().and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default()
}

/// Whether the data layer's `actor` is who `role` says acts: the same
/// operator, app, bot, or agent's thread.
pub fn acts_as(actor: &ar_data::Actor, role: &Role) -> bool {
    match (actor, role) {
        (ar_data::Actor::Operator, Role::Operator) | (ar_data::Actor::App, Role::App) => true,
        (ar_data::Actor::Bot { id }, Role::Bot { id: bot, .. }) => id == bot,
        (ar_data::Actor::Agent { thread }, Role::Agent { thread: own }) => *thread == own.id,
        _ => false,
    }
}

/// The data layer's actor for `role`.
pub fn actor(role: &Role) -> ar_data::Actor {
    match role {
        Role::Operator => ar_data::Actor::Operator,
        Role::App => ar_data::Actor::App,
        Role::Bot { id, .. } => ar_data::Actor::Bot { id: id.clone() },
        Role::Agent { thread } => ar_data::Actor::Agent { thread: thread.id.clone() },
    }
}

/// A change to the tasks, for `role`, which the action's actor must be.
#[derive(Debug)]
pub struct TaskAction {
    pub role: Role,
    pub op: Op,
    thread_agent: Option<crate::AgentSpec>,
    /// What it did and the tasks after it, once it applied.
    done: Mutex<Option<(Applied, Tasks)>>,
}

impl TaskAction {
    pub fn new(role: Role, op: Op) -> Self {
        Self { role, op, thread_agent: None, done: Mutex::new(None) }
    }

    /// The agent of a thread reused for this start or continuation.
    #[must_use]
    pub fn with_thread_agent(mut self, agent: Option<crate::AgentSpec>) -> Self {
        self.thread_agent = agent;
        self
    }

    /// What it did and the tasks after it, once applied (and committed).
    pub fn take(&self) -> Option<(Applied, Tasks)> {
        self.done.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl Action for TaskAction {
    fn name(&self) -> &'static str {
        match self.op.unwrapped() {
            Op::Create(_) => "task.create",
            Op::RequestReview { .. } => "task.request_review",
            Op::PinReview { .. } => "task.pin_review",
            Op::ReviewPinned { .. } => "task.review_pinned",
            Op::ReviewPinFailed { .. } => "task.review_pin_failed",
            Op::ReviewRequester { .. } => "task.review_requester",
            Op::ReviewMerged { .. } => "task.review_merged",
            Op::OverrideGate { .. } => "task.override_gate",
            Op::WorkMerged { .. } => "task.work_merged",
            Op::ReviewComment { .. } => "task.review_comment",
            Op::EditReview { .. } => "task.edit_review",
            Op::EditReviewComment { .. } => "task.edit_review_comment",
            Op::AddReviewer { .. } => "task.add_reviewer",
            Op::Delete { .. } => "task.delete",
            Op::Restore { .. } => "task.restore",
            Op::Edit { .. } => "task.edit",
            Op::SetStatus { .. } => "task.set_status",
            Op::Assign { .. } => "task.assign",
            Op::SetParent { .. } => "task.set_parent",
            Op::Block { .. } => "task.block",
            Op::Unblock { .. } => "task.unblock",
            Op::Attach { .. } => "task.attach",
            Op::PickUp { .. } => "task.pick_up",
            Op::Detach { .. } => "task.detach",
            Op::Start { .. } => "task.start",
            Op::StartPlanning { .. } => "task.start_planning",
            Op::Comment { .. } | Op::CommentForOperator { .. } => "task.comment",
            Op::SetWatch { .. } => "task.set_watch",
            Op::SetWatcher { .. } => "task.set_watcher",
            Op::AddFiles { .. } => "task.add_files",
            Op::RemoveFile { .. } => "task.remove_file",
            Op::Complete { .. } => "task.complete",
            Op::Answer { .. } => "task.answer",
            Op::Continue { .. } => "task.continue",
            Op::SetIdle { .. } => "task.set_idle",
            Op::WritePlan { .. } => "task.write_plan",
            Op::DecidePlan { .. } => "task.decide_plan",
            Op::ForOperator(_) | Op::Private(_) | Op::Reply { .. } => unreachable!("unwrapped above"),
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), DataRefused> {
        let done = run(tx, &self.role, &self.op, self.thread_agent.as_ref())?;
        *self.done.lock().unwrap_or_else(PoisonError::into_inner) = Some(done);
        Ok(())
    }
}

/// The texts `op` rewrites of an item on a host, with the files already uploaded there linked by
/// their address ([`crate::hosted::files::as_hosted`]).
fn uploaded_links(tx: &Tx<'_>, tasks: &Tasks, op: &mut Op) -> Result<(), Error> {
    use crate::hosted::files::{linear_text, review_text};
    let read = tx.read();
    match op {
        Op::ForOperator(inner) | Op::Private(inner) | Op::Reply { op: inner, .. } => {
            return uploaded_links(tx, tasks, inner);
        }
        Op::Edit { id, edit } => {
            if let (Some(task), Some(text)) = (tasks.get(*id), &mut edit.purpose) {
                *text = linear_text(&read, task.remote.as_ref(), text)?;
            }
        }
        Op::EditReview { id, summary: Some(text), .. } | Op::EditReviewComment { id, text: Some(text), .. } => {
            if let Some(review) = tasks.review(*id) {
                *text = review_text(&read, review, text)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Applies `op` for `role` in `tx`: the tasks as the transaction sees them,
/// changed by the rules, and what changed written back.
pub(crate) fn run(
    tx: &mut Tx<'_>,
    role: &Role,
    op: &Op,
    thread_agent: Option<&crate::AgentSpec>,
) -> Result<(Applied, Tasks), DataRefused> {
    if !acts_as(tx.actor(), role) {
        return Err(DataRefused::NotAllowed(format!("{:?} can't act on the tasks as {role:?}", tx.actor())));
    }
    run_as(tx, role, op, thread_agent)
}

/// [`run`], for a role the transaction's actor was found to act as: the git
/// connector pinning what a review shows (`crate::pull_request_git`) acts as the app.
pub(crate) fn run_as(
    tx: &mut Tx<'_>,
    role: &Role,
    op: &Op,
    thread_agent: Option<&crate::AgentSpec>,
) -> Result<(Applied, Tasks), DataRefused> {
    applied_as(tx, role, op, thread_agent)?.map_err(refused)
}

/// [`run_as`], with the rules' refusal as a value: nothing is written then,
/// and the transaction can go on (an error of the data layer is still one).
pub(crate) fn try_run_as(
    tx: &mut Tx<'_>,
    role: &Role,
    op: &Op,
) -> Result<Result<(Applied, Tasks), Refused>, DataRefused> {
    applied_as(tx, role, op, None)
}

fn applied_as(
    tx: &mut Tx<'_>,
    role: &Role,
    op: &Op,
    thread_agent: Option<&crate::AgentSpec>,
) -> Result<Result<(Applied, Tasks), Refused>, DataRefused> {
    // Nothing changes while the tasks from before aren't in.
    ar_data::import::refuse_while_unimported(tx, crate::legacy::DOMAIN)?;
    let mut tasks = load(&tx.read()).map_err(invalid)?;
    let before = tasks.clone();
    let default_model = if matches!(op, Op::Start { .. }) {
        // One of Claude Code's or Codex's own is given to the ticket before it starts.
        let settings = ar_data::settings::read(&tx.read()).map_err(invalid)?;
        if settings.own_default().is_some() { None } else { settings.default_model }
    } else {
        None
    };
    // A bot named by its name is kept by its id.
    let mut op = op.clone();
    if let Err(refused) = crate::participants::resolve_bots(&mut op, &ar_store::bots::all(&tx.read()).map_err(invalid)?)
    {
        return Ok(Err(refused));
    }
    crate::participants::resolve_people(&mut op, tasks.former());
    crate::asked::resolve(&tx.read(), &tasks, role, &mut op)?;
    let reply = match crate::replies::resolve(&tx.read(), &tasks, &mut op)? {
        Ok(reply) => reply,
        Err(refused) => return Ok(Err(refused)),
    };
    // Files already uploaded stay linked by their address.
    uploaded_links(tx, &tasks, &mut op).map_err(invalid)?;
    // A ticket made for a host is checked against its connection, and takes its id there.
    if let Op::Create(new) = &mut op
        && let Err(refused) = crate::hosted::linear_edits::resolve_new_host(&tx.read(), &tasks, new)
    {
        return Ok(Err(refused));
    }
    // The merge gate: approving waits for the checks, merging also for the fetch and the rebase.
    let mut gate_breach = None;
    match op.unwrapped() {
        Op::Answer { id, answer } if answer.verdict.merges() => {
            if let Some(review) = tasks.review(*id) {
                let reasons = crate::pull_request_checks::reasons(
                    &tx.read(),
                    review,
                    crate::pull_request_checks::Gate::of(&answer.verdict),
                    Some(tx.now()),
                )
                .map_err(invalid)?;
                if !reasons.is_empty() {
                    return Ok(Err(Refused::Invalid(crate::pull_request_checks::refusal(*id, &reasons))));
                }
            }
        }
        Op::OverrideGate { id, note, .. } => {
            let Some(review) = tasks.review(*id) else {
                return Ok(Err(Refused::NoReview(crate::PullRequestRef::Id(*id))));
            };
            let head = review.request.snapshot.as_ref().map_or_default(|snapshot| snapshot.head.clone());
            let mut open = review.clone();
            open.request.gate_override = None;
            let reasons = crate::pull_request_checks::reasons(
                &tx.read(),
                &open,
                crate::pull_request_checks::Gate::Merge,
                Some(tx.now()),
            )
            .map_err(invalid)?;
            op = Op::OverrideGate { id: *id, note: note.clone(), head, reasons };
        }
        Op::ReviewMerged { id, .. } => {
            // Merged by hand, or approved without the gate's say: the merge stands, and the timeline says so.
            if let Some(review) = tasks.review(*id)
                && !review.request.answer.as_ref().is_some_and(|answer| answer.verdict.merges())
            {
                let reasons = crate::pull_request_checks::reasons(
                    &tx.read(),
                    review,
                    crate::pull_request_checks::Gate::Merge,
                    None,
                )
                .map_err(invalid)?;
                gate_breach = Some((*id, reasons)).filter(|(_, reasons)| !reasons.is_empty());
            }
        }
        _ => {}
    }
    let applied = tasks.apply_with_threads(role, op.clone(), tx.now(), default_model.as_deref(), |thread| {
        Ok(tx
            .read()
            .get::<StoredThread>(&thread.id)
            .map_err(|err| Refused::Invalid(err.to_string()))?
            .filter(|stored| stored.repo_key == repo_key(&thread.repo))
            .map(|stored| stored.meta))
    });
    // Refused by the rules, it wrote nothing.
    let mut applied = match applied {
        Ok(applied) => applied,
        Err(refused) => return Ok(Err(refused)),
    };
    if let Some((id, reasons)) = gate_breach {
        tasks.record_gate_breach(id, reasons, tx.now());
    }
    applied.reply = reply;
    applied.askers = askers(&tx.read(), &tasks, &applied)?;
    write(tx, role, &before, &mut tasks, &applied)?;
    // What the review shows is the git connector's to pin, once it's recorded.
    if let (Op::RequestReview { review: crate::NewPullRequest { pin: Some(pin), .. }, .. }, Some(review)) =
        (&op, applied.review.and_then(|id| tasks.review(id)))
    {
        crate::pull_request_git::ask_pin(tx, review, pin);
    }
    crate::review_delivery::queue(tx, &tasks, &applied)?;
    crate::hosted::github_edits::queue(tx, &before, &tasks, &op, &role.actor())?;
    crate::routing_history::follow_task(tx, &before, &tasks, &applied, thread_agent)?;
    Ok(Ok((applied, tasks)))
}

/// Who hears a comment of the operator's in `applied` as the reply to them, by the history from before it.
fn askers(read: &Reader<'_>, tasks: &Tasks, applied: &Applied) -> Result<Vec<(TaskId, crate::Actor)>, DataRefused> {
    let mut found = Vec::new();
    for id in applied.changed() {
        let commented = applied.entries.iter().any(|(of, entry)| {
            *of == id && entry.actor == crate::Actor::Operator && matches!(entry.change, Change::Comment { .. })
        });
        if let Some(task) = tasks.get(id).filter(|_| commented) {
            let rows = history_rows(read, id).map_err(invalid)?;
            let thread = applied.reply.as_ref().map(|reply| reply.root);
            found.extend(crate::asked::on_ticket(task, &rows, thread).into_iter().map(|by| (id, by)));
        }
    }
    Ok(found)
}

/// Appends entries to a ticket's persistent history in its current transaction.
pub(crate) fn append_history<'a>(
    tx: &mut Tx<'_>,
    id: TaskId,
    entries: impl IntoIterator<Item = &'a Entry>,
) -> Result<(), DataRefused> {
    write_history(tx, id, entries, None)
}

fn write_history<'a>(
    tx: &mut Tx<'_>,
    id: TaskId,
    entries: impl IntoIterator<Item = &'a Entry>,
    local: Option<&Task>,
) -> Result<(), DataRefused> {
    let task = id.key();
    let kept = tx.read().count_where::<HistoryEntry>("json_extract(body, '$.task') = ?2", &[&task]).map_err(invalid)?;
    let first = u64::try_from(kept).unwrap_or(u64::MAX - 1) + 1;
    for (n, entry) in (first..).zip(entries) {
        let row = HistoryEntry { task: id, n, entry: entry.clone() };
        if let Some(task) = local {
            crate::hosted::linear_edits::queue_comment(tx, task, &row)?;
        }
        tx.put(&row);
    }
    Ok(())
}

/// Writes what changed from `before` to `tasks`, with the history `applied` added.
fn write(
    tx: &mut Tx<'_>,
    role: &Role,
    before: &Tasks,
    tasks: &mut Tasks,
    applied: &Applied,
) -> Result<(), DataRefused> {
    for task in tasks.records() {
        let previous = before.get_including_deleted(task.id);
        if previous != Some(task) {
            if let Some(previous) = previous {
                crate::hosted::linear_edits::queue_issue(tx, previous, task)?;
            } else {
                crate::hosted::linear_edits::queue_create(tx, task)?;
            }
            crate::hosted::linear_relations::queue(tx, previous, task, tasks)?;
            tx.put(task);
            if let Some(thread) = &task.threads.executing
                && task.is_open()
                && previous.is_none_or(|old| {
                    !old.is_open()
                        || old.threads.executing.as_ref() != Some(thread)
                        || old.works_for() != task.works_for()
                })
            {
                crate::participants::write_task_party(tx, thread, &task.works_for())?;
            }
            // Its planner works for its owner as its worker does.
            if let Some(thread) = &task.threads.planner
                && task.is_open()
                && previous.is_none_or(|old| {
                    !old.is_open()
                        || old.threads.planner.as_ref() != Some(thread)
                        || old.works_for() != task.works_for()
                })
            {
                crate::participants::write_task_party(tx, thread, &task.works_for())?;
            }
        }
    }
    // So does the thread that merges its work.
    for (thread, task) in tasks.mergers().filter(|(_, task)| task.is_open()) {
        let same = before
            .merged_by(thread)
            .is_some_and(|old| old.id == task.id && old.is_open() && old.works_for() == task.works_for());
        if !same {
            crate::participants::write_task_party(tx, thread, &task.works_for())?;
        }
    }
    for id in applied.changed() {
        let entries = applied.entries.iter().filter(|(of, _)| *of == id).map(|(_, entry)| entry);
        write_history(tx, id, entries, tasks.get_including_deleted(id))?;
    }
    if tasks.next_number() != before.next_number() {
        tx.put(&Counter { next: tasks.next_number() });
    }
    for review in tasks.review_records() {
        if before.review_records().find(|old| old.id == review.id) != Some(review) {
            tx.put(review);
        }
    }
    if tasks.next_review_number() != before.next_review_number() {
        tx.put(&PullRequestCounter { next: tasks.next_review_number() });
    }
    write_plans(tx, role, before, tasks)?;
    archive_done_plans(tx, before, tasks)
}

/// Archives the plan of each ticket that just became done: its document leaves the Documents
/// explorer but stays as it was otherwise. Cancelling archives nothing, nor does reopening restore.
fn archive_done_plans(tx: &mut Tx<'_>, before: &Tasks, tasks: &Tasks) -> Result<(), DataRefused> {
    for task in tasks.records() {
        let was_done = before.get_including_deleted(task.id).is_some_and(|old| old.status == Status::Done);
        if task.status != Status::Done || was_done {
            continue;
        }
        if let Some(document) = tasks.plan(task.id).and_then(|plan| plan.document) {
            documents::archive_plan(tx, document)?;
        }
    }
    Ok(())
}

/// Keeps the Plans that changed in their documents: the document is made (in the Plans folder, linked to
/// its ticket) with the plan's first version, each new version is one of the document's, and the ticket
/// keeps how each stands.
fn write_plans(tx: &mut Tx<'_>, role: &Role, before: &Tasks, tasks: &mut Tasks) -> Result<(), DataRefused> {
    let changed: Vec<Plan> = tasks
        .plan_records()
        .filter(|plan| before.plan_records().find(|old| old.task == plan.task) != Some(*plan))
        .cloned()
        .collect();
    for plan in changed {
        let document = if let Some(document) = plan.document {
            document
        } else {
            let first = plan.versions.first().ok_or_else(|| DataRefused::Invalid("A plan has a version".into()))?;
            let ticket = tasks.get_including_deleted(plan.task);
            let title = crate::plan::document_title(plan.task, ticket.map_or("", |task| task.title.as_str()));
            let document = documents::new_plan_document(tx, &title, first.author.clone(), first.written)?;
            documents::link_plan(tx, role, plan.task, document)?;
            tasks.set_plan_document(plan.task, document);
            document
        };
        let kept = before.plan_records().find(|old| old.task == plan.task).and_then(|old| old.versions.last());
        let kept = kept.map_or(0, |last| last.n);
        for version in plan.versions.iter().filter(|version| version.n > kept) {
            documents::put_plan_version(
                tx,
                &DocVersion {
                    document,
                    n: version.n,
                    text: version.text.clone(),
                    author: version.author.clone(),
                    written: version.written,
                    note: version.note.clone(),
                },
            )?;
        }
        tx.put(&plan.record(document));
    }
    Ok(())
}

/// The tasks' refusal, as the data layer's.
pub fn refused(refused: Refused) -> DataRefused {
    match refused {
        Refused::NotFound(_) | Refused::NoReview(_) => DataRefused::NotFound(refused.to_string()),
        Refused::NotAllowed(why) => DataRefused::NotAllowed(why),
        Refused::Invalid(why) => DataRefused::Invalid(why),
    }
}

// By value, to pass to `map_err`.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn invalid(err: Error) -> DataRefused {
    DataRefused::Invalid(err.to_string())
}
