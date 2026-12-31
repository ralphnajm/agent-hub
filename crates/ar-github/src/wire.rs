//! Typed responses to the REST list and the GraphQL read of one pull request.

use std::collections::BTreeMap;

use ar_tasks::hosted::PulledPerson;
use ar_tasks::hosted::pull_requests::{
    PulledCheck, PulledPullRequest, PulledPullRequestComment, PulledRound, PulledThread,
};
use ar_tasks::model::{MergeCommit, Verdict};
use ar_tasks::pull_request::PullRequestChecks;
use ar_tasks::pull_request_checks::CheckState;
use ar_tasks::{Account, RemoteId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Listed {
    pub number: u64,
    pub updated_at: String,
    pub state: String,
    // These can change independently of the PR's updatedAt (e.g. a push to its base).
    head: ListedTip,
    base: ListedTip,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct ListedTip {
    sha: String,
    #[serde(rename = "ref")]
    branch: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Person {
    /// `User` or `Bot`; none on a requested reviewer, which is read as one kind.
    #[serde(rename = "__typename")]
    kind: Option<String>,
    id: Option<String>,
    database_id: Option<u64>,
    login: String,
    name: Option<String>,
    email: Option<String>,
    url: String,
    avatar_url: Option<String>,
}

struct People<'a> {
    viewer: &'a Account,
    others: BTreeMap<String, PulledPerson>,
}

impl People<'_> {
    fn add(&mut self, person: Person) -> String {
        if self.viewer.login.as_ref().is_some_and(|viewer| viewer.eq_ignore_ascii_case(&person.login)) {
            return self.viewer.id.clone();
        }
        let id = person.id.unwrap_or_else(|| person.login.to_ascii_lowercase());
        self.others.insert(
            id.clone(),
            PulledPerson {
                active: true,
                app: person.kind.as_deref() == Some("Bot"),
                github: person.database_id,
                id: id.clone(),
                name: person.name.filter(|name| !name.is_empty()).unwrap_or_else(|| person.login.clone()),
                login: Some(person.login),
                email: person.email.filter(|email| !email.is_empty()),
                avatar: person.avatar_url,
                url: Some(person.url),
            },
        );
        id
    }
}

#[derive(Debug, Deserialize)]
struct Nodes<T> {
    nodes: Option<Vec<Option<T>>>,
}

fn nodes<T>(connection: Option<Nodes<T>>) -> impl Iterator<Item = T> {
    connection.and_then(|connection| connection.nodes).into_iter().flatten().flatten()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    id: String,
    number: u64,
    url: String,
    title: String,
    body: String,
    state: String,
    is_draft: bool,
    created_at: String,
    updated_at: String,
    author: Option<Person>,
    head_ref_name: String,
    head_ref_oid: String,
    head_repository: Option<HeadRepository>,
    base_ref_name: String,
    base_ref_oid: String,
    merge_commit: Option<Commit>,
    merged_at: Option<String>,
    review_decision: Option<String>,
    status_check_rollup: Option<Rollup>,
    assignees: Option<Nodes<Person>>,
    review_requests: Option<Nodes<Requested>>,
    latest_opinionated_reviews: Option<Nodes<Opinion>>,
    latest_reviews: Option<Nodes<LatestReview>>,
    reviews: Option<Nodes<Round>>,
    review_threads: Option<Nodes<Thread>>,
    comments: Option<Nodes<Comment>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadRepository {
    name_with_owner: String,
}

/// A reviewer's latest review that approves or requests changes.
#[derive(Debug, Deserialize)]
struct Opinion {
    state: String,
    author: Option<Login>,
}

#[derive(Debug, Deserialize)]
struct Login {
    login: String,
}

#[derive(Debug, Deserialize)]
struct LatestReview {
    state: String,
    author: Option<Person>,
}

/// The status checks of the head commit.
#[derive(Debug, Deserialize)]
struct Rollup {
    state: String,
    contexts: Option<Contexts>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contexts {
    page_info: Option<PageInfo>,
    nodes: Option<Vec<Option<Context>>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum Context {
    CheckRun(CheckRun),
    StatusContext(StatusContext),
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckRun {
    name: String,
    status: String,
    conclusion: Option<String>,
    details_url: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    #[serde(default)]
    is_required: bool,
    check_suite: Option<Suite>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Suite {
    workflow_run: Option<WorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct WorkflowRun {
    workflow: Option<Workflow>,
}

#[derive(Debug, Deserialize)]
struct Workflow {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusContext {
    context: String,
    state: String,
    target_url: Option<String>,
    description: Option<String>,
    created_at: Option<String>,
    #[serde(default)]
    is_required: bool,
}

impl Context {
    fn pulled(self) -> Option<PulledCheck> {
        match self {
            Self::CheckRun(run) => Some(run.pulled()),
            Self::StatusContext(status) => Some(status.pulled()),
            Self::Other => None,
        }
    }
}

impl CheckRun {
    fn pulled(self) -> PulledCheck {
        let (state, reason) = match (self.status.as_str(), self.conclusion.as_deref()) {
            ("IN_PROGRESS", _) => (CheckState::Running, None),
            ("COMPLETED", Some("SUCCESS")) => (CheckState::Passed, None),
            ("COMPLETED", Some("NEUTRAL")) => (CheckState::Passed, Some("neutral".to_owned())),
            ("COMPLETED", Some("SKIPPED")) => (CheckState::Skipped, None),
            ("COMPLETED", Some("TIMED_OUT")) => (CheckState::TimedOut, None),
            ("COMPLETED", Some("CANCELLED" | "STALE")) => (CheckState::Cancelled, None),
            // Failure, a startup failure, an action it needs, or a conclusion we don't know.
            ("COMPLETED", _) => (CheckState::Failed, None),
            _ => (CheckState::Queued, None),
        };
        let workflow = self.check_suite.and_then(|suite| suite.workflow_run?.workflow).map(|workflow| workflow.name);
        PulledCheck {
            name: workflow.map_or_else(|| self.name.clone(), |workflow| format!("{workflow} / {}", self.name)),
            state,
            required: self.is_required,
            url: self.details_url.filter(|url| !url.is_empty()),
            started: self.started_at.as_deref().map(seconds),
            ended: self.completed_at.as_deref().map(seconds).filter(|_| state != CheckState::Running),
            reason,
        }
    }
}

impl StatusContext {
    fn pulled(self) -> PulledCheck {
        let state = match self.state.as_str() {
            "SUCCESS" => CheckState::Passed,
            "FAILURE" | "ERROR" => CheckState::Failed,
            _ => CheckState::Queued,
        };
        PulledCheck {
            name: self.context,
            state,
            required: self.is_required,
            url: self.target_url.filter(|url| !url.is_empty()),
            started: self.created_at.as_deref().map(seconds),
            ended: None,
            reason: self.description.filter(|text| !text.is_empty()),
        }
    }
}

impl Rollup {
    /// The checks listed (the last of a name wins), and whether GitHub has more than it sent.
    fn pulled(self) -> (Vec<PulledCheck>, bool) {
        let Some(contexts) = self.contexts else { return (Vec::new(), false) };
        let truncated = contexts.page_info.is_some_and(|page| page.has_next_page);
        let mut checks: Vec<PulledCheck> = Vec::new();
        for check in contexts.nodes.into_iter().flatten().flatten().filter_map(Context::pulled) {
            match checks.iter_mut().find(|kept| kept.name == check.name) {
                Some(kept) => *kept = check,
                None => checks.push(check),
            }
        }
        (checks, truncated)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Requested {
    requested_reviewer: Option<RequestedReviewer>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum RequestedReviewer {
    User(Person),
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    oid: String,
    message_headline: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Round {
    id: String,
    url: String,
    body: String,
    author: Option<Person>,
    state: String,
    submitted_at: Option<String>,
    created_at: String,
    last_edited_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    id: String,
    path: String,
    line: Option<u32>,
    start_line: Option<u32>,
    original_line: Option<u32>,
    original_start_line: Option<u32>,
    diff_side: String,
    start_diff_side: Option<String>,
    is_resolved: bool,
    is_outdated: bool,
    comments: Option<Nodes<Comment>>,
}

#[derive(Debug, Deserialize)]
struct Id {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    id: String,
    url: String,
    body: String,
    author: Option<Person>,
    created_at: String,
    last_edited_at: Option<String>,
    state: Option<String>,
    pull_request_review: Option<Id>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    pull_request: Option<PullRequest>,
}

#[derive(Debug, Deserialize)]
struct Data {
    repository: Option<Repository>,
}

#[derive(Debug, Deserialize)]
pub struct Graph {
    data: Option<Data>,
    #[serde(default)]
    errors: Vec<GraphError>,
}

#[derive(Debug, Deserialize)]
struct GraphError {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    path: Vec<serde_json::Value>,
}

impl GraphError {
    /// An error on the status checks alone (a token without the right to read them).
    fn on_checks(&self) -> bool {
        self.path.iter().any(|step| step.as_str() == Some("statusCheckRollup"))
    }
}

#[derive(Debug, Deserialize)]
pub struct ReviewNodes {
    data: Option<NodeData>,
    #[serde(default)]
    errors: Vec<GraphError>,
}

#[derive(Debug, Deserialize)]
struct NodeData {
    nodes: Vec<Option<Id>>,
}

impl ReviewNodes {
    pub fn found(self, expected: usize) -> Option<impl Iterator<Item = bool>> {
        let nodes = self.data?.nodes;
        if nodes.len() != expected || self.errors.iter().any(|error| error.kind.as_deref() != Some("NOT_FOUND")) {
            return None;
        }
        Some(nodes.into_iter().map(|node| node.is_some()))
    }
}

impl Graph {
    /// GitHub returns a null pull request with `NOT_FOUND` for a deleted item.
    /// A missing repository or a partial response may be a permission or service error.
    pub fn pull_request(self) -> Result<Option<PullRequest>, ()> {
        let repo = self.data.and_then(|data| data.repository).ok_or(())?;
        // A token that can't read the checks still reads the pull request, with none of them.
        if repo.pull_request.is_some() && self.errors.iter().all(GraphError::on_checks) {
            return Ok(repo.pull_request);
        }
        if self.errors.is_empty()
            || (repo.pull_request.is_none() && self.errors.iter().all(|err| err.kind.as_deref() == Some("NOT_FOUND")))
        {
            Ok(repo.pull_request)
        } else {
            Err(())
        }
    }
}

fn seconds(text: &str) -> i64 {
    text.parse::<jiff::Timestamp>().map_or(0, jiff::Timestamp::as_second)
}

fn remote(id: String, url: String) -> RemoteId {
    RemoteId { id: Some(id), url: Some(url) }
}

impl PullRequest {
    pub fn pulled(self, viewer: &Account) -> (PulledPullRequest, Vec<PulledPerson>) {
        let mut people = People { viewer, others: BTreeMap::new() };
        let author = self.author.map(|person| people.add(person));
        let requested: Vec<_> = nodes(self.review_requests)
            .filter_map(|r| match r.requested_reviewer? {
                RequestedReviewer::User(person) => Some(person),
                RequestedReviewer::Other => None,
            })
            .collect();
        let decision = self.review_decision.as_deref();
        let latest: Vec<_> = nodes(self.latest_opinionated_reviews).collect();
        let changes_requested = changes_stand(decision, &latest, &requested);
        let approved = decision == Some("APPROVED")
            || (decision.is_none()
                && !changes_requested
                && latest.iter().any(|review| {
                    review.state == "APPROVED" && review.author.as_ref().is_some_and(|by| !asked_again(by, &requested))
                }));
        let reviewers: Vec<_> = requested.into_iter().map(|person| people.add(person)).collect();
        let assigned = nodes(self.assignees).map(|person| people.add(person)).collect::<Vec<_>>();
        let rounds: Vec<_> = nodes(self.reviews).filter_map(|round| round.pulled(&mut people)).collect();
        let reviewer_answers = reviewer_answers(&mut people, author.as_ref(), &rounds, self.latest_reviews, latest);
        let threads: Vec<_> = nodes(self.review_threads).map(|thread| thread.pulled(&mut people)).collect();
        let comments: Vec<_> = nodes(self.comments).map(|comment| comment.pulled(&mut people)).collect();
        let involves_viewer = author.as_ref() == Some(&viewer.id)
            || reviewers.contains(&viewer.id)
            || reviewer_answers.contains_key(&viewer.id)
            || assigned.contains(&viewer.id)
            || viewer.login.as_deref().is_some_and(|login| {
                std::iter::once(self.body.as_str())
                    .chain(rounds.iter().map(|r| r.body.as_str()))
                    .chain(comments.iter().map(|c| c.body.as_str()))
                    .chain(threads.iter().flat_map(|t| t.comments.iter().map(|c| c.body.as_str())))
                    .any(|body| mentions(body, login))
            });
        let checks = match self.status_check_rollup.as_ref().map(|check| check.state.as_str()) {
            Some("SUCCESS") => PullRequestChecks::Passing,
            Some("FAILURE" | "ERROR") => PullRequestChecks::Failing,
            Some("PENDING" | "EXPECTED") => PullRequestChecks::Running,
            _ => PullRequestChecks::None,
        };
        let checks_unreported = self.status_check_rollup.as_ref().is_some_and(|rollup| rollup.state == "EXPECTED");
        let (check_runs, checks_truncated) = self.status_check_rollup.map_or_else(Default::default, Rollup::pulled);
        let merged = self.merge_commit.zip(self.merged_at).map(|(commit, at)| MergeCommit {
            commit: commit.oid,
            subject: commit.message_headline,
            at: seconds(&at),
        });
        let review = PulledPullRequest {
            id: self.id,
            number: self.number,
            url: self.url,
            title: self.title,
            body: self.body,
            author,
            reviewers,
            reviewer_answers,
            branch: self.head_ref_name,
            head_repo: self.head_repository.map(|repo| repo.name_with_owner),
            head: self.head_ref_oid,
            base_branch: self.base_ref_name,
            base: self.base_ref_oid,
            created: seconds(&self.created_at),
            updated: seconds(&self.updated_at),
            open: self.state == "OPEN",
            draft: self.is_draft,
            changes_requested,
            approved,
            involves_viewer,
            checks,
            check_runs,
            checks_unreported,
            checks_truncated,
            merged,
            rounds,
            threads,
            comments,
        };
        (review, people.others.into_values().collect())
    }
}

/// Keep submitted reviewers alongside the requests, using the latest opinion if a
/// reviewer followed it with a comment-only review.
fn reviewer_answers(
    people: &mut People<'_>,
    author: Option<&String>,
    rounds: &[PulledRound],
    latest_reviews: Option<Nodes<LatestReview>>,
    latest: Vec<Opinion>,
) -> BTreeMap<String, Verdict> {
    let mut reviewer_answers = BTreeMap::new();
    let mut by_time: Vec<_> = rounds.iter().collect();
    by_time.sort_by_key(|round| round.at);
    for round in by_time {
        let Some(id) = round.by.as_ref().filter(|id| Some(*id) != author) else { continue };
        reviewer_answers.insert(id.clone(), round.verdict.clone());
    }
    for latest in nodes(latest_reviews) {
        let Some((person, verdict)) = latest.author.zip(review_verdict(&latest.state)) else { continue };
        let id = people.add(person);
        if Some(&id) != author {
            reviewer_answers.insert(id, verdict);
        }
    }
    // A later review with only comments doesn't take back a standing opinion.
    for opinion in latest {
        if let Some((reviewer, verdict)) = opinion.author.zip(review_verdict(&opinion.state)) {
            let id = if people.viewer.login.as_deref().is_some_and(|login| login.eq_ignore_ascii_case(&reviewer.login))
            {
                Some(&people.viewer.id)
            } else {
                people
                    .others
                    .values()
                    .find(|p| p.login.as_deref().is_some_and(|login| login.eq_ignore_ascii_case(&reviewer.login)))
                    .map(|p| &p.id)
            };
            if let Some(id) = id.filter(|id| Some(*id) != author) {
                reviewer_answers.insert(id.clone(), verdict);
            }
        }
    }
    reviewer_answers
}

/// Whether a request for changes still makes the pull request wait on its author.
///
/// GitHub takes a reviewer off the requested ones when they submit a review, so one who
/// requested changes and is requested again was asked to look at it again. GitHub's own
/// decision stays "changes requested" then.
fn changes_stand(decision: Option<&str>, latest: &[Opinion], requested: &[Person]) -> bool {
    if decision == Some("APPROVED") {
        return false;
    }
    let mut blocking = latest.iter().filter(|review| review.state == "CHANGES_REQUESTED").peekable();
    // A decision with no review listed for it is taken at its word.
    if blocking.peek().is_none() {
        return decision == Some("CHANGES_REQUESTED");
    }
    blocking.any(|review| review.author.as_ref().is_none_or(|by| !asked_again(by, requested)))
}

fn asked_again(by: &Login, requested: &[Person]) -> bool {
    requested.iter().any(|asked| asked.login.eq_ignore_ascii_case(&by.login))
}

/// A GitHub user mention (GitHub logins are ASCII alphanumeric and hyphen).
fn mentions(body: &str, login: &str) -> bool {
    let name_char = |c: char| c.is_ascii_alphanumeric() || c == '-';
    body.match_indices('@').any(|(at, _)| {
        !body[..at].ends_with(name_char)
            && body[at + 1..].get(..login.len()).is_some_and(|name| name.eq_ignore_ascii_case(login))
            && !body[at + login.len() + 1..].starts_with(|c| name_char(c) || c == '/')
    })
}

fn review_verdict(state: &str) -> Option<Verdict> {
    match state {
        "APPROVED" => Some(Verdict::Approved),
        "CHANGES_REQUESTED" => Some(Verdict::ChangesRequested),
        "COMMENTED" | "DISMISSED" => Some(Verdict::Commented),
        _ => None,
    }
}

impl Round {
    fn pulled(self, people: &mut People<'_>) -> Option<PulledRound> {
        let verdict = review_verdict(&self.state)?;
        Some(PulledRound {
            remote: remote(self.id, self.url),
            by: self.author.map(|person| people.add(person)),
            at: seconds(self.submitted_at.as_deref().unwrap_or(&self.created_at)),
            verdict,
            body: self.body,
            edited: self.last_edited_at.as_deref().map(seconds),
        })
    }
}

impl Comment {
    fn pulled(self, people: &mut People<'_>) -> PulledPullRequestComment {
        PulledPullRequestComment {
            remote: remote(self.id, self.url),
            by: self.author.map(|person| people.add(person)),
            at: seconds(&self.created_at),
            body: self.body,
            edited: self.last_edited_at.as_deref().map(seconds),
            round: self.pull_request_review.map(|round| round.id),
        }
    }
}

impl Thread {
    fn pulled(self, people: &mut People<'_>) -> PulledThread {
        let mut comments: Vec<_> =
            nodes(self.comments).filter(|c| c.state.as_deref() != Some("PENDING")).map(|c| c.pulled(people)).collect();
        comments.sort_by_key(|comment| comment.at);
        let end = self.line.or(self.original_line);
        let start = if self.line.is_some() { self.start_line } else { self.original_start_line };
        let old_side = self.diff_side == "LEFT";
        let start_old_side = self
            .start_diff_side
            .as_deref()
            .map(|side| side == "LEFT")
            .filter(|side| *side != old_side && start.is_some() && end.is_some());
        PulledThread {
            id: self.id,
            path: self.path,
            line: start.or(end),
            end_line: end.filter(|_| start.is_some()),
            old_side,
            start_old_side,
            resolved: self.is_resolved,
            outdated: self.is_outdated,
            comments,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recorded_pull_includes_a_review_round_and_thread_with_their_ids() {
        let response: Graph = serde_json::from_str(include_str!("../tests/fixtures/pull_17.json")).unwrap();
        let viewer = Account { id: "583231".into(), login: Some("ada".into()), url: None };
        let (review, people) = response.pull_request().unwrap().unwrap().pulled(&viewer);
        assert!(review.involves_viewer);
        assert_eq!(review.reviewers, ["583231"]);
        assert_eq!(review.checks, PullRequestChecks::Running);
        assert_eq!(review.head_repo.as_deref(), Some("grace/demo"));
        assert_eq!(review.rounds[0].verdict, Verdict::Approved);
        assert_eq!(review.threads[0].comments[0].round, review.rounds[0].remote.id);
        assert_eq!(review.threads[0].comments.len(), 2);
        assert_eq!((review.threads[0].line, review.threads[0].end_line), (Some(4), Some(5)));
        assert!(review.threads[0].resolved);
        assert!(people.iter().any(|person| person.name == "Grace Hopper"));
        assert!(!people.iter().any(|person| person.login.as_deref() == Some("ada")));
    }

    #[test]
    fn a_bot_is_told_from_a_human_and_each_has_their_number() {
        let mut json: serde_json::Value = serde_json::from_str(include_str!("../tests/fixtures/pull_17.json")).unwrap();
        let pull = &mut json["data"]["repository"]["pullRequest"];
        for (of, kind, number) in [("author", "User", 5_550_199), ("comments", "Bot", 254)] {
            let person = if of == "author" { &mut pull[of] } else { &mut pull[of]["nodes"][0]["author"] };
            person["__typename"] = kind.into();
            person["databaseId"] = number.into();
            if kind == "Bot" {
                (person["id"], person["login"]) = ("BOT_updates".into(), "updates".into());
            }
        }
        let viewer = Account { id: "583231".into(), login: Some("ada".into()), url: None };
        let graph: Graph = serde_json::from_value(json).unwrap();
        let people = graph.pull_request().unwrap().unwrap().pulled(&viewer).1;
        let of = |id: &str| people.iter().find(|person| person.id == id).map(|person| (person.app, person.github));
        assert_eq!(of("BOT_updates"), Some((true, Some(254))));
        assert_eq!(of("U_pat"), Some((false, None)));
    }

    fn pulled_from(json: &str) -> PulledPullRequest {
        let viewer = Account { id: "583231".into(), login: Some("ada".into()), url: None };
        let graph: Graph = serde_json::from_str(json).unwrap();
        graph.pull_request().unwrap().unwrap().pulled(&viewer).0
    }

    #[test]
    fn the_status_checks_come_in_with_their_state_requirement_and_link() {
        let review = pulled_from(include_str!("../tests/fixtures/pull_20_checks.json"));
        assert_eq!(review.checks, PullRequestChecks::Failing);
        assert!(!review.checks_truncated);
        let by = |name: &str| review.check_runs.iter().find(|run| run.name == name).unwrap_or_else(|| panic!("{name}"));
        let built = by("CI / build");
        assert_eq!((built.state, built.required), (CheckState::Passed, true));
        assert_eq!(built.url.as_deref(), Some("https://github.com/fixture/demo/actions/runs/1"));
        assert!(built.started.is_some() && built.ended > built.started);
        assert_eq!(by("CI / tests").state, CheckState::Failed);
        let preview = by("CI / deploy preview");
        assert_eq!((preview.state, preview.required, preview.ended), (CheckState::Running, false, None));
        assert_eq!(by("CI / docs").state, CheckState::Skipped);
        assert_eq!(by("external scan").state, CheckState::Queued, "no workflow, so the bare name");
        let legacy = by("ci/legacy");
        assert_eq!((legacy.state, legacy.required), (CheckState::Queued, true));
        assert_eq!(legacy.reason.as_deref(), Some("Waiting for a runner"));
        assert_eq!(review.check_runs.len(), 6, "a kind of check we don't know is left out");
    }

    #[test]
    fn every_conclusion_and_status_maps_to_a_state() {
        let run = |status: &str, conclusion: Option<&str>| {
            serde_json::from_value::<CheckRun>(serde_json::json!({
                "name": "x", "status": status, "conclusion": conclusion, "isRequired": true,
            }))
            .unwrap()
            .pulled()
        };
        let state = |status, conclusion| run(status, conclusion).state;
        for status in ["QUEUED", "WAITING", "PENDING", "REQUESTED"] {
            assert_eq!(state(status, None), CheckState::Queued);
        }
        assert_eq!(state("IN_PROGRESS", None), CheckState::Running);
        for (conclusion, expected) in [
            ("SUCCESS", CheckState::Passed),
            ("NEUTRAL", CheckState::Passed),
            ("SKIPPED", CheckState::Skipped),
            ("FAILURE", CheckState::Failed),
            ("STARTUP_FAILURE", CheckState::Failed),
            ("ACTION_REQUIRED", CheckState::Failed),
            ("TIMED_OUT", CheckState::TimedOut),
            ("CANCELLED", CheckState::Cancelled),
            ("STALE", CheckState::Cancelled),
        ] {
            assert_eq!(state("COMPLETED", Some(conclusion)), expected, "{conclusion}");
        }
        assert_eq!(run("COMPLETED", Some("NEUTRAL")).reason.as_deref(), Some("neutral"));
        let status = |state: &str| {
            serde_json::from_value::<StatusContext>(serde_json::json!({"context": "c", "state": state}))
                .unwrap()
                .pulled()
                .state
        };
        assert_eq!(status("SUCCESS"), CheckState::Passed);
        assert_eq!(status("PENDING"), CheckState::Queued);
        assert_eq!(status("EXPECTED"), CheckState::Queued);
        assert_eq!(status("FAILURE"), CheckState::Failed);
        assert_eq!(status("ERROR"), CheckState::Failed);
    }

    #[test]
    fn more_checks_than_were_read_are_flagged_and_the_last_of_a_name_wins() {
        let nodes = serde_json::json!([
            {"__typename": "StatusContext", "context": "ci", "state": "FAILURE"},
            {"__typename": "StatusContext", "context": "ci", "state": "SUCCESS"},
        ]);
        let rollup: Rollup = serde_json::from_value(serde_json::json!({
            "state": "SUCCESS", "contexts": {"pageInfo": {"hasNextPage": true}, "nodes": nodes},
        }))
        .unwrap();
        let (runs, truncated) = rollup.pulled();
        assert!(truncated);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].state, CheckState::Passed);
    }

    #[test]
    fn a_token_that_cannot_read_the_checks_still_reads_the_pull_request() {
        let review = pulled_from(include_str!("../tests/fixtures/pull_21_checks_forbidden.json"));
        assert_eq!(review.number, 21);
        assert_eq!(review.check_runs.len(), 0);
        let other =
            r#"{"data":{"repository":{"pullRequest":null}},"errors":[{"type":"FORBIDDEN","path":["repository"]}]}"#;
        assert!(serde_json::from_str::<Graph>(other).unwrap().pull_request().is_err());
    }

    #[test]
    fn a_reviewer_asked_again_no_longer_holds_the_pull_request_on_its_author() {
        // Ada and Grace are what GitHub lists after a review and a re-request.
        let changes = |asked: &[&str], latest: &[(&str, &str)]| {
            let mut graph: serde_json::Value =
                serde_json::from_str(include_str!("../tests/fixtures/pull_19_rerequested.json")).unwrap();
            let pr = &mut graph["data"]["repository"]["pullRequest"];
            pr["reviewRequests"]["nodes"] = asked
                .iter()
                .map(|login| {
                    serde_json::json!({"requestedReviewer": {
                        "__typename": "User", "login": login, "url": format!("https://github.com/{login}"),
                    }})
                })
                .collect();
            pr["latestOpinionatedReviews"]["nodes"] = latest
                .iter()
                .map(|(login, state)| serde_json::json!({"state": state, "author": {"login": login}}))
                .collect();
            pulled_from(&graph.to_string()).changes_requested
        };
        let recorded = pulled_from(include_str!("../tests/fixtures/pull_19_rerequested.json"));
        assert!(!recorded.changes_requested);
        assert_eq!(recorded.reviewers, ["583231"]);
        let (ada, grace) = (("ada", "CHANGES_REQUESTED"), ("grace", "CHANGES_REQUESTED"));
        assert!(changes(&[], &[ada]), "not asked again");
        assert!(!changes(&["Ada"], &[ada]), "logins differ only in case");
        assert!(changes(&["ada"], &[ada, grace]), "another's request for changes stands");
        assert!(!changes(&["ada", "grace"], &[ada, grace]));
        assert!(!changes(&["ada"], &[ada, ("grace", "APPROVED")]));
    }

    #[test]
    fn approval_comes_from_the_decision_or_latest_opinions_when_there_is_no_rule() {
        let mut graph: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/pull_17.json")).unwrap();
        let path = "/data/repository/pullRequest";
        let pr = graph.pointer_mut(path).unwrap();
        pr["reviewDecision"] = serde_json::json!("APPROVED");
        assert!(pulled_from(&graph.to_string()).approved);
        let pr = graph.pointer_mut(path).unwrap();
        pr["reviewDecision"] = serde_json::Value::Null;
        pr["latestOpinionatedReviews"]["nodes"] =
            serde_json::json!([{"state": "APPROVED", "author": {"login": "some-reviewer"}}]);
        assert!(pulled_from(&graph.to_string()).approved);
        graph.pointer_mut(path).unwrap()["reviewDecision"] = serde_json::json!("REVIEW_REQUIRED");
        assert!(!pulled_from(&graph.to_string()).approved);
    }

    #[test]
    fn mentions_handle_login_boundaries_and_case() {
        assert!(mentions("Would @Ada take a look?", "ada"));
        assert!(!mentions("@adam, @ada-team, me@ada.test, and @ada/team", "ada"));
    }
}
