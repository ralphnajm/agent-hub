//! Poll each selected repository's pull list conditionally. A change to a list
//! page is cheap to inspect, and a PR's conversation only needs a GraphQL read
//! if its list entry changed or its review is on screen.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ar_data::sync::Context;
use ar_http::Request;
use ar_profiles::Profiles;
use ar_tasks::connection::{Connection, HostedRepo, PullRequests, connection, repo_sync_off};
use ar_tasks::hosted::PulledPerson;
use ar_tasks::hosted::pull_requests::{PulledPullRequests, by_repo, refresh_requests};
use ar_tasks::{Account, ConnectionAction, Host, HostedAction, PullRequest, PullRequestId};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::wire::{self, Graph, Listed, ReviewNodes};
use crate::{API, CHECK_EVERY, Failure, GithubConnector};

pub const POLL_EVERY: Duration = Duration::from_mins(1);
pub const SCREEN_EVERY: Duration = Duration::from_secs(15);
/// How often a repo's whole pull list is walked, to notice the ones gone and what changes without
/// moving a pull request's `updated_at` (a push to its base). The passes between stop at the first
/// page with nothing new: a big repo's list is hundreds of pages.
const FULL_EVERY: Duration = Duration::from_hours(1);
const PAGE_SIZE: usize = 10;
/// Raised when a pull request is read differently: the stored ones it changes are read again,
/// though they didn't change on GitHub. 1: re-requests; 2: approvals; 3: reviewers' answers; 4:
/// people's pictures; 5: their numbers and which are bots; 6: the repository their commits are in.
const READING: u32 = 6;
/// How many pictures may fail in one read before the rest wait for the next, so it's never long
/// without a network.
const PICTURE_FAILURES: usize = 3;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cursor {
    viewer: String,
    selection: PullRequests,
    repos: BTreeMap<String, RepoCursor>,
    refresh: u64,
    #[serde(default)]
    page_size: usize,
    #[serde(default)]
    reference_at: i64,
    #[serde(default)]
    reference: Option<Reference>,
    #[serde(default)]
    jobs: VecDeque<Job>,
    #[serde(default)]
    reading: u32,
    /// Of the connection's viewer, read with their account.
    #[serde(default)]
    profile: Profile,
}

/// What GitHub says of the viewer besides their account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Profile {
    pub name: Option<String>,
    /// The address they show on their profile, if any.
    pub email: Option<String>,
    /// Where their picture is on GitHub.
    pub picture: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Reference {
    viewer: Option<Account>,
    pending: VecDeque<HostedRepo>,
    repos: Vec<HostedRepo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Job {
    List {
        repo: String,
        page: usize,
    },
    /// `backfill`: queued by a repo's first listing, so a review it adds is an old one coming in.
    Read {
        repo: String,
        number: u64,
        #[serde(default)]
        backfill: bool,
    },
    Missing {
        repo: String,
        ids: Vec<(PullRequestId, String)>,
    },
}

impl Job {
    fn repo(&self) -> &str {
        match self {
            Self::List { repo, .. } | Self::Read { repo, .. } | Self::Missing { repo, .. } => repo,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RepoCursor {
    /// The list's pages as last read, with only the rows that can matter (see [`matters`]).
    pages: Vec<Page>,
    /// The latest `updated_at` listed by the last pass to end.
    newest: Option<String>,
    /// The same, of the pass under way.
    #[serde(default)]
    passing: Option<String>,
    /// When the whole list was last walked (Unix seconds); 0 before the first time.
    checked_at: i64,
    /// The repo's folder, whose change has the list read again from the start.
    #[serde(default)]
    path: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Page {
    etag: Option<String>,
    next: bool,
    rows: Vec<Listed>,
}

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::Unreachable(ar_http::Error::Failed(error.to_string()))
}

impl GithubConnector {
    pub(super) fn pull_reviews(&self, ctx: &mut Context<'_>, token: &str, from_cli: bool) -> Result<(), Failure> {
        let host = Host::Github;
        let connected =
            ctx.read(|read| connection(read, host)).map_err(failed)?.unwrap_or_else(|| Connection::new(host));
        if !connected.on {
            self.more_pages.set(false);
            self.list_due.set(Some(Instant::now() + POLL_EVERY));
            self.screen_due.set(None);
            return Ok(());
        }
        if ctx.is_stopping() {
            return Ok(());
        }
        if let Some(limited) = self.rate_limit() {
            return Err(limited);
        }
        // A trigger can run before the next paced deadline. Keep it due without
        // sleeping out a long gap on the worker or sending early.
        if self.pacer.ready_at().is_some() {
            self.more_pages.set(true);
            return Ok(());
        }
        let mut cursor: Cursor =
            ctx.cursor().cloned().and_then(|cursor| serde_json::from_value(cursor).ok()).unwrap_or_default();
        let now = jiff::Timestamp::now().as_second();
        let explicit = cursor.refresh != connected.refresh;
        if explicit
            || (cursor.reference.is_none()
                && (connected.viewer.is_none()
                    || now.saturating_sub(cursor.reference_at) >= CHECK_EVERY.as_secs().cast_signed()))
        {
            cursor.refresh = connected.refresh;
            cursor.reference = Some(self.reference());
        }
        if cursor.reference.is_some() {
            self.read_reference(ctx, &mut cursor, token, from_cli, &connected, now)?;
            self.more_pages.set(true);
        } else if let Some(viewer) = &connected.viewer {
            let profile = cursor.profile.clone();
            let client = Pull { ctx, token, viewer, profile, connector: self };
            client.step(&mut cursor, &connected)?;
            self.more_pages.set(!cursor.jobs.is_empty());
        }
        ctx.set_cursor(Some(json!(cursor)));
        Ok(())
    }

    fn reference(&self) -> Reference {
        let mut seen = BTreeSet::new();
        let pending = (self.sources.repos)()
            .into_iter()
            .filter_map(|path| {
                let name = ar_profiles::github_repository(&path)?;
                seen.insert(name.clone()).then_some(HostedRepo { path, name, reachable: false, push: None })
            })
            .collect();
        Reference { pending, ..Reference::default() }
    }

    fn read_reference(
        &self,
        ctx: &Context<'_>,
        cursor: &mut Cursor,
        token: &str,
        from_cli: bool,
        connected: &Connection,
        now: i64,
    ) -> Result<(), Failure> {
        let Some(reference) = cursor.reference.as_mut() else { return Ok(()) };
        if reference.viewer.is_none() {
            let (viewer, profile) = self.viewer(token)?;
            reference.viewer = Some(viewer);
            cursor.profile = profile;
        } else if let Some(mut repo) = reference.pending.pop_front() {
            let found = self.reachable(token, &repo.name)?;
            repo.reachable = found.is_some();
            repo.push = found.and_then(|found| found.push);
            reference.repos.push(repo);
        }
        if !reference.pending.is_empty() {
            return Ok(());
        }
        let reference = cursor.reference.take().expect("a reference scan is in progress");
        if ctx
            .read(|read| connection(read, Host::Github))
            .map_err(failed)?
            .is_some_and(|current| !current.on || current.refresh != connected.refresh)
        {
            return Ok(());
        }
        let viewer = reference.viewer.expect("the first request reads the viewer");
        ctx.apply(&ConnectionAction::Verified {
            host: Host::Github,
            viewer,
            teams: Vec::new(),
            repos: reference.repos,
            from_cli,
        })
        .map_err(failed)?;
        cursor.reference_at = now;
        self.list_due.set(None);
        Ok(())
    }
}

struct Pull<'a, 'ctx> {
    ctx: &'a Context<'ctx>,
    token: &'a str,
    viewer: &'a Account,
    profile: Profile,
    connector: &'a GithubConnector,
}

impl Pull<'_, '_> {
    fn step(&self, cursor: &mut Cursor, connected: &Connection) -> Result<(), Failure> {
        let selection = connected.scope.pull_requests;
        let changed_scope = cursor.selection != selection || cursor.viewer != self.viewer.id;
        if changed_scope || cursor.page_size != PAGE_SIZE {
            cursor.repos.clear();
            cursor.jobs.clear();
            cursor.viewer.clone_from(&self.viewer.id);
            cursor.selection = selection;
            cursor.page_size = PAGE_SIZE;
            self.connector.list_due.set(None);
        }
        // Each repo's own setting, read once per step.
        let off = self.ctx.read(repo_sync_off).map_err(failed)?;
        cursor.repos.retain(|name, _| {
            connected.repos.iter().any(|repo| repo.name == *name && repo.reachable && !off.contains(&repo.path))
        });
        if cursor.reading < READING {
            // Get the current decisions even when the list entry hasn't changed.
            for repo in connected.repos.iter().filter(|repo| repo.reachable && !off.contains(&repo.path)) {
                let old = self.ctx.read(|read| by_repo(read, &repo.name)).map_err(failed)?;
                cursor.jobs.extend(old.iter().filter(|r| r.is_open()).filter_map(|review| {
                    let number = review.request.hosted.as_ref()?.number;
                    Some(Job::Read { repo: repo.name.clone(), number, backfill: false })
                }));
            }
            cursor.reading = READING;
        }
        let queued = cursor.jobs.len();
        self.schedule(cursor, connected, &off)?;
        if cursor.jobs.len() > queued {
            return Ok(());
        }
        while let Some(job) = cursor.jobs.pop_front() {
            let Some(repo) = connected.repos.iter().find(|repo| repo.name == job.repo() && !off.contains(&repo.path))
            else {
                continue;
            };
            if !repo.reachable && !matches!(job, Job::Missing { .. }) {
                continue;
            }
            // One HTTP request per engine pull. On failure the engine keeps the
            // last durable queue, so this exact job is first on the next pull.
            return match job {
                Job::List { page, .. } => self.list(repo, cursor, page),
                Job::Read { number, backfill, .. } => self.store_review(repo, selection, number, backfill),
                Job::Missing { ids, .. } => self.check_missing(repo, selection, &ids),
            };
        }
        Ok(())
    }

    fn schedule(&self, cursor: &mut Cursor, connected: &Connection, off: &BTreeSet<PathBuf>) -> Result<(), Failure> {
        let now = Instant::now();
        if cursor.jobs.is_empty() && self.connector.list_due.get().is_none_or(|due| due <= now) {
            for repo in connected.repos.iter().filter(|repo| !off.contains(&repo.path)) {
                if repo.reachable {
                    cursor.jobs.push_back(Job::List { repo: repo.name.clone(), page: 0 });
                } else {
                    let old = self.ctx.read(|read| by_repo(read, &repo.name)).map_err(failed)?;
                    queue_missing(cursor, repo, old.iter().filter(|review| review.is_open()));
                }
            }
            self.connector.list_due.set(Some(now + POLL_EVERY));
        }

        let asked = self.ctx.read(refresh_requests).map_err(failed)?;
        let screen_due = self.connector.screen_due.get().is_some_and(|due| due <= now);
        let shown = (self.connector.on_screen)().into_iter().filter(|_| screen_due);
        let wanted: BTreeSet<_> = asked.into_iter().map(|request| request.review).chain(shown).collect();
        if screen_due {
            self.connector.screen_due.set(Some(now + SCREEN_EVERY));
        }
        for id in wanted {
            let review = self.ctx.read(|read| ar_tasks::data::review(read, id)).map_err(failed)?;
            let Some((repo, number)) = review.and_then(|r| Some((r.remote?.scope?, r.request.hosted?.number))) else {
                continue;
            };
            if connected.repos.iter().any(|r| r.name == repo && r.reachable && !off.contains(&r.path)) {
                let read = Job::Read { repo, number, backfill: false };
                if !cursor.jobs.contains(&read) {
                    cursor.jobs.push_front(read);
                }
            }
        }
        Ok(())
    }

    fn send(&self, request: Request) -> Result<ar_http::Response, Failure> {
        self.connector.send(self.token, request)
    }

    /// Page `n` of `repo`'s list, and whether it's as last read (`kept`).
    fn page(&self, repo: &HostedRepo, n: usize, kept: Option<&Page>) -> Result<(Page, bool), Failure> {
        let mut request = Request::get(format!(
            "{API}/repos/{}/pulls?state=all&sort=updated&direction=desc&per_page={PAGE_SIZE}&page={n}",
            repo.name
        ));
        if let Some(etag) = kept.and_then(|page| page.etag.as_deref()) {
            request = request.header("If-None-Match", etag);
        }
        let response = self.send(request)?;
        if response.status == 304 {
            let kept = kept.cloned().ok_or_else(|| failed("GitHub sent an unexpected 304 response"))?;
            return Ok((kept, true));
        }
        if !response.ok() {
            return Err(failed(format!("GitHub answered: {}", response.reason(self.token))));
        }
        let rows =
            serde_json::from_str(&response.body).map_err(|_| failed("GitHub sent an unreadable pull request list"))?;
        let next =
            response.header("link").is_some_and(|link| link.split(',').any(|entry| entry.contains("rel=\"next\"")));
        Ok((Page { etag: response.header("etag").map(str::to_owned), next, rows }, false))
    }

    fn read(&self, repo: &HostedRepo, number: u64) -> Result<Option<wire::PullRequest>, Failure> {
        let (owner, name) = repo.name.split_once('/').ok_or_else(|| failed("Invalid GitHub repository name"))?;
        let request = Request::post_json(
            format!("{API}/graphql"),
            &json!({
                "operationName": "PullRequest", "query": include_str!("pull.graphql"),
                "variables": { "owner": owner, "repo": name, "number": number },
            }),
        );
        let response = self.send(request)?;
        if !response.ok() {
            return Err(failed(format!("GitHub answered: {}", response.reason(self.token))));
        }
        let graph: Graph =
            serde_json::from_str(&response.body).map_err(|_| failed("GitHub sent an unreadable pull request"))?;
        graph.pull_request().map_err(|()| {
            self.connector
                .rate_limit()
                .unwrap_or_else(|| failed(format!("GitHub answered: {}", response.reason(self.token))))
        })
    }

    /// The viewer as someone to store, with the file of their picture.
    fn viewer(&self) -> PulledPerson {
        let mut viewer = PulledPerson {
            active: true,
            app: false,
            github: self.viewer.id.parse().ok(),
            id: self.viewer.id.clone(),
            name: self.profile.name.clone().or_else(|| self.viewer.login.clone()).unwrap_or_default(),
            login: self.viewer.login.clone(),
            email: self.profile.email.clone(),
            avatar: self.connector.profiles.as_ref().and(self.profile.picture.clone()),
            url: self.viewer.url.clone(),
        };
        if let Some(profiles) = &self.connector.profiles {
            keep_pictures(profiles, std::slice::from_mut(&mut viewer));
        }
        viewer
    }

    fn empty(&self, repo: &HostedRepo, selection: PullRequests) -> PulledPullRequests {
        PulledPullRequests {
            repo: repo.path.clone(),
            scope: repo.name.clone(),
            selection,
            viewer: self.viewer(),
            people: Vec::new(),
            reviews: Vec::new(),
            missing: Vec::new(),
            backfill: false,
            asked_at: jiff::Timestamp::now().as_second(),
        }
    }

    fn store(&self, page: PulledPullRequests) -> Result<(), Failure> {
        self.ctx.apply(&HostedAction::StoreReviews(Box::new(page))).map_err(failed)?;
        Ok(())
    }

    fn store_review(
        &self,
        repo: &HostedRepo,
        selection: PullRequests,
        number: u64,
        backfill: bool,
    ) -> Result<(), Failure> {
        let mut page = self.empty(repo, selection);
        page.backfill = backfill;
        if let Some(pr) = self.read(repo, number)? {
            let (review, mut people) = pr.pulled(self.viewer);
            if let Some(profiles) = &self.connector.profiles {
                keep_pictures(profiles, &mut people);
            }
            page.reviews.push(review);
            page.people = people;
        } else {
            let old = self.ctx.read(|read| by_repo(read, &repo.name)).map_err(failed)?;
            page.missing.extend(
                old.iter().filter(|r| r.request.hosted.as_ref().is_some_and(|pr| pr.number == number)).map(|r| r.id),
            );
        }
        self.store(page)
    }

    fn list(&self, repo: &HostedRepo, cursor: &mut Cursor, n: usize) -> Result<(), Failure> {
        let previous = cursor.repos.entry(repo.name.clone()).or_default();
        if previous.path.as_ref().is_some_and(|path| *path != repo.path) {
            *previous = RepoCursor::default();
        }
        previous.path = Some(repo.path.clone());
        let (mut page, unchanged) = self.page(repo, n + 1, previous.pages.get(n))?;
        let old = self.ctx.read(|read| by_repo(read, &repo.name)).map_err(failed)?;
        let known: BTreeMap<_, _> = old.iter().filter_map(|r| Some((r.request.hosted.as_ref()?.number, r))).collect();
        let seen_before: BTreeMap<_, _> =
            previous.pages.iter().rev().flat_map(|page| &page.rows).map(|row| (row.number, row)).collect();
        // Its pages haven't all been listed yet, so what they hold isn't news.
        let backfill = previous.checked_at == 0;
        for row in &page.rows {
            let old = known.get(&row.number).copied();
            let read = Job::Read { repo: repo.name.clone(), number: row.number, backfill };
            if matters(row, &known)
                && (seen_before.get(&row.number) != Some(&row)
                    || old.is_some_and(|old| old.repo.as_ref() != Some(&repo.path)))
                && !cursor.jobs.contains(&read)
            {
                cursor.jobs.push_back(read);
            }
        }
        let now = jiff::Timestamp::now().as_second();
        let full = now.saturating_sub(previous.checked_at) >= FULL_EVERY.as_secs().cast_signed();
        // Sorted by `updated_at`: past a row older than the last pass saw, nothing has changed.
        let caught_up = unchanged
            || page.rows.last().is_some_and(|row| previous.newest.as_ref().is_some_and(|at| row.updated_at < *at));
        if n == 0 {
            // A page as last read lists nothing newer than it did then.
            let listed = page.rows.first().map(|row| row.updated_at.clone()).filter(|_| !unchanged);
            previous.passing = listed.max(previous.newest.clone());
        }
        let next = page.next;
        page.rows.retain(|row| matters(row, &known));
        if let Some(cached) = previous.pages.get_mut(n) {
            *cached = page;
        } else {
            previous.pages.push(page);
        }
        if next && (full || !caught_up) {
            cursor.jobs.push_back(Job::List { repo: repo.name.clone(), page: n + 1 });
        } else {
            previous.newest = previous.passing.take().or_else(|| previous.newest.take());
            if !next {
                previous.pages.truncate(n + 1);
            }
            if full && !next {
                let seen: BTreeSet<_> =
                    previous.pages.iter().flat_map(|page| &page.rows).map(|row| row.number).collect();
                previous.checked_at = now;
                // Pages can shift while read. Confirm missing items before closing them.
                queue_missing(
                    cursor,
                    repo,
                    known
                        .iter()
                        .filter_map(|(number, review)| (review.is_open() && !seen.contains(number)).then_some(*review)),
                );
            }
        }
        // The connection's viewer becomes the operator even on an empty repo.
        if n == 0 {
            self.store(self.empty(repo, cursor.selection))?;
        }
        Ok(())
    }

    fn check_missing(
        &self,
        repo: &HostedRepo,
        selection: PullRequests,
        batch: &[(PullRequestId, String)],
    ) -> Result<(), Failure> {
        let ids: Vec<_> = batch.iter().map(|(_, id)| id).collect();
        let response = self.send(Request::post_json(
            format!("{API}/graphql"),
            &json!({
                "operationName": "ReviewNodes",
                "query": "query ReviewNodes($ids: [ID!]!) { nodes(ids: $ids) { id } }",
                "variables": { "ids": ids },
            }),
        ))?;
        let found = serde_json::from_str::<ReviewNodes>(&response.body)
            .ok()
            .filter(|_| response.ok())
            .and_then(|result| result.found(batch.len()));
        let Some(found) = found else {
            return Err(self
                .connector
                .rate_limit()
                .unwrap_or_else(|| failed(format!("GitHub answered: {}", response.reason(self.token)))));
        };
        let mut pulled = self.empty(repo, selection);
        pulled.missing.extend(batch.iter().zip(found).filter_map(|((id, _), found)| (!found).then_some(*id)));
        if !pulled.missing.is_empty() {
            self.store(pulled)?;
        }
        Ok(())
    }
}

/// Whether a listed row can have its pull request read: it's open, or already a review here.
fn matters(row: &Listed, known: &BTreeMap<u64, &PullRequest>) -> bool {
    row.state == "open" || known.contains_key(&row.number)
}

fn queue_missing<'a>(cursor: &mut Cursor, repo: &HostedRepo, reviews: impl Iterator<Item = &'a PullRequest>) {
    let ids: Vec<_> = reviews.filter_map(|review| Some((review.id, review.remote.as_ref()?.id.clone()?))).collect();
    for batch in ids.chunks(PAGE_SIZE) {
        cursor.jobs.push_back(Job::Missing { repo: repo.name.clone(), ids: batch.to_vec() });
    }
}

/// Replaces each person's `avatar` (GitHub's address) with the file of their picture. One that
/// can't be fetched is none, so the picture they had stays.
fn keep_pictures(profiles: &Profiles, people: &mut [PulledPerson]) {
    let mut failed = 0;
    for person in people {
        let Some(url) = person.avatar.take().filter(|_| failed < PICTURE_FAILURES) else { continue };
        let file = profiles.picture(&person.id, &url);
        failed += usize::from(file.is_none());
        person.avatar = file.map(|file| file.to_string_lossy().into_owned());
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ar_profiles::{CommandError, CommandRunner};

    use super::*;

    /// Answers a picture for every address but those of people who are gone, and counts them.
    struct Network(Arc<AtomicUsize>);

    impl CommandRunner for Network {
        fn gh(&self, _: &Path, _: &[&str]) -> Result<Vec<u8>, CommandError> {
            panic!("a picture is no question to GitHub's API")
        }

        fn download_avatar(&self, url: &str) -> Option<Vec<u8>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            (!url.contains("gone")).then(|| include_bytes!("../../ar-linear/tests/fixtures/grace.png").to_vec())
        }
    }

    #[test]
    fn peoples_pictures_are_stored_as_files() {
        let dir = tempfile::tempdir().unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let profiles = Profiles::with_runner(dir.path(), Network(asked.clone()));
        let people = |names: &[&str]| -> Vec<PulledPerson> {
            let person = |name: &&str| PulledPerson {
                app: false,
                github: None,
                active: true,
                id: format!("U_{name}"),
                name: (*name).to_owned(),
                login: None,
                email: None,
                avatar: Some(format!("https://avatars.githubusercontent.com/{name}?v=4")),
                url: None,
            };
            names.iter().map(person).collect()
        };
        let mut found = people(&["grace", "gone-1", "gone-2", "gone-3", "linus"]);
        keep_pictures(&profiles, &mut found);
        assert!(Path::new(found[0].avatar.as_deref().unwrap()).is_file());
        // Nothing answers after a few: the rest wait for the next read, which doesn't ask those again.
        assert!(found[1..].iter().all(|person| person.avatar.is_none()));
        assert_eq!(asked.load(Ordering::SeqCst), 4);
        let mut again = people(&["linus", "grace", "gone-1"]);
        keep_pictures(&profiles, &mut again);
        assert!(again[0].avatar.is_some() && again[2].avatar.is_none());
        assert_eq!(again[1].avatar, found[0].avatar);
        assert_eq!(asked.load(Ordering::SeqCst), 5);
    }
}
