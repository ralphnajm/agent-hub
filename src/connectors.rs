//! The agents as the sync engine's connectors (`ar_data::sync`): each agent's
//! CLI is a service the app pulls from on the engine's worker threads. A pull
//! answers what the app asked of the agent (`ar_data::catalog`): its
//! readiness, models and offer in a repo, from a short session there, and a
//! repo's setup, from the agent's files. The usage of a provider's plan
//! (`ar_data::usage`) has a connector of its own, whichever agents run on it.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use ar_agents::usage::{ResetRequest, UsageStatus};
use ar_agents::{
    Adapter, AgentKind, Capabilities, DetectedAgent, Event, ModelOption, Provider, Readiness, SlashCommand,
    StartOptions, Subagent,
};
use ar_data::catalog::{self, Asked, CatalogAction, CatalogRequest};
use ar_data::sync::{Connector, ConnectorStatus, Context, Outcome, Schedule, SyncError, Trigger};
use ar_data::usage::{self, APPLY_RESET, PlanUsage, UsageAction, UsageRefresh, key as agent_key};
use ar_data::{Action, Effect, Entity as _};
use ar_pi::account::Account as _;
use ar_repo::grep::Running;
use ar_repo::worktree::NotRemoved;
use ar_store::git_content::{self, ContentRequest, GitContentAction};
use ar_store::git_data::{self, GitAction, GitRequest, GitState};
use ar_store::git_fetch::{self, FetchAction, FetchRequest};
use ar_store::git_graph::{self, GraphAction, GraphRequest};
use ar_store::git_history::{self, GitHistoryAction, HistoryRequest};
use ar_store::git_refs::ReadRefs;
use ar_store::git_search::{self, GitSearch, SearchAction};
use ar_store::git_working::{self, WorkingAction, WorkingRequest};
use ar_store::processes;
use ar_store::thread_data;
use ar_store::ui_state::HistoryOf;
use ar_store::worktree_sweep::{self, SweepRequest};
use ar_tasks::PullRequest;
use ar_tasks::code::{self, CopyAction};
use ar_tasks::hosted::publish;
use ar_tasks::pull_request_git::{self, MergeClaim, PullRequestGitAction, PullRequestGitRequest};
use ar_tasks::{PullRequestId, TaskId};

use crate::agents;
use crate::clock::now;

/// How often a plan's usage is read again while the app is open.
const REFRESH: Duration = Duration::from_mins(5);
/// How often a plan with no data (or no answer) is read on schedule.
const QUIET: Duration = Duration::from_hours(1);
/// How long after a window resets the plan's usage is read again, so the provider has reset it too.
const AFTER_RESET: i64 = 15;
/// How long a session asked what the agent offers has to say it.
const PROBE: Duration = Duration::from_secs(30);

/// An agent as last detected, shared with its connector: it can be updated
/// while the connector runs.
pub type SharedAgent = Arc<Mutex<DetectedAgent>>;

/// One agent's CLI, pulled from by the sync engine.
pub struct AgentConnector {
    kind: AgentKind,
    agent: SharedAgent,
    adapter: &'static dyn Adapter,
    name: String,
}

impl AgentConnector {
    /// The connectors of `agents`, those the app can drive.
    pub fn all(agents: Vec<SharedAgent>) -> Vec<Box<dyn Connector>> {
        agents
            .into_iter()
            .filter_map(|agent| {
                let kind = agent.lock().unwrap_or_else(PoisonError::into_inner).kind;
                let adapter = agents::adapter(kind)?;
                let name = agent_key(kind);
                Some(Box::new(Self { kind, agent, adapter, name }) as Box<dyn Connector>)
            })
            .collect()
    }

    fn agent(&self) -> DetectedAgent {
        detected(&self.agent)
    }

    /// Answers `requests`, asked by `started`.
    fn answer(&self, requests: Vec<CatalogRequest>, started: i64, ctx: &Context<'_>) -> Vec<Box<dyn Action>> {
        let detected = self.agent();
        let (agent, version) = (self.kind, detected.version.clone().unwrap_or_default());
        let home = std::env::home_dir().unwrap_or_default();
        let mut readiness: Option<Readiness> = None;
        let mut actions: Vec<Box<dyn Action>> = Vec::new();
        for request in requests {
            if ctx.is_stopping() {
                break;
            }
            let repo = request.repo;
            match request.asked {
                Asked::Setup => {
                    let config = self.adapter.repo_config(&repo, &home);
                    actions.push(Box::new(CatalogAction::SetUp { agent, repo, asked_at: started, config }));
                }
                Asked::Offer => {
                    // Whether it can be used, once a pull: a supported version, signed in.
                    let ready = readiness.get_or_insert_with(|| {
                        let checked = self.adapter.check(&detected);
                        actions.push(Box::new(CatalogAction::Checked {
                            agent,
                            version: version.clone(),
                            readiness: checked.clone(),
                        }));
                        checked
                    });
                    let ready = matches!(ready, Readiness::Ready | Readiness::Unknown(_));
                    let Probe { models, settings, mut capabilities } =
                        if ready { self.probe(&repo, ctx) } else { Probe::default() };
                    // The repo's files say which commands are skills, which the agent says
                    // only once a conversation starts.
                    if let Some(offered) = capabilities.as_mut() {
                        let files = self.adapter.repo_config(&repo, &home);
                        with_files(offered, files.commands, files.subagents);
                    }
                    let (model, effort) = settings.unwrap_or_default();
                    actions.push(Box::new(CatalogAction::Offered {
                        agent,
                        version: version.clone(),
                        repo,
                        asked_at: started,
                        models,
                        model,
                        effort,
                        capabilities,
                    }));
                }
            }
        }
        actions
    }

    /// Asks the agent, in a short session in `repo`, what it offers.
    fn probe(&self, repo: &Path, ctx: &Context<'_>) -> Probe {
        let mut probe = Probe::default();
        // Without the user's MCP servers, whose status is the app's own to find (`crate::mcp_probe`).
        let mut options = StartOptions::default();
        crate::mcp::for_probe(&mut options);
        let session = match self.adapter.launch(&self.agent(), repo, &options) {
            Ok(session) => session,
            Err(err) => {
                tracing::warn!("Couldn't ask {} what it offers: {err:#}", self.kind.name());
                return probe;
            }
        };
        let events = session.events();
        let deadline = Instant::now() + PROBE;
        while probe.models.is_none() || probe.settings.is_none() {
            match events.try_recv() {
                Ok(Event::Models(options)) => probe.models = Some(options),
                Ok(Event::Settings { model, effort }) => probe.settings = Some((model, effort)),
                Ok(Event::Capabilities(offered)) => probe.capabilities = Some(offered),
                Ok(Event::Exited { .. }) | Err(async_channel::TryRecvError::Closed) => break,
                Ok(_) => {}
                Err(async_channel::TryRecvError::Empty) => {
                    if Instant::now() >= deadline || ctx.is_stopping() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
        // Dropping the session ends the agent's process.
        drop(session);
        probe
    }
}

/// What a short session said the agent offers.
#[derive(Default)]
struct Probe {
    models: Option<Vec<ModelOption>>,
    /// The model and effort it uses unless told otherwise.
    settings: Option<(Option<String>, Option<String>)>,
    capabilities: Option<Capabilities>,
}

impl Connector for AgentConnector {
    fn name(&self) -> &str {
        &self.name
    }

    /// An interval, for the pull it starts with: what was asked before the
    /// connector ran (as its agent was turned on) triggers nothing.
    fn schedule(&self) -> Schedule {
        Schedule {
            interval: Some(REFRESH),
            triggers: vec![Trigger::Change(CatalogRequest::KIND)],
            ..Schedule::default()
        }
    }

    /// The CLI is local: it's always there to ask.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let started = now();
        let requests = ctx.read(|read| catalog::requests(read, self.kind))?;
        Ok(self.answer(requests, started, ctx))
    }

    fn push(&self, effect: &Effect, _ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Rejected { message: format!("{} doesn't do {}", self.kind.name(), effect.kind) })
    }
}

pub fn detected(agent: &SharedAgent) -> DetectedAgent {
    agent.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The usage of one provider's plan, read through an agent that runs on it.
pub struct PlanConnector {
    provider: Provider,
    /// The agents it can be read through, the preferred first.
    through: Vec<SharedAgent>,
    /// When it was last read (Unix seconds, as the read started), and whether
    /// that read had no plan data, so it's read again only hourly.
    last_read: Cell<Option<(i64, bool)>>,
    last_refresh: Cell<u64>,
}

impl PlanConnector {
    /// The connectors of the plans that `agents` run on.
    pub fn all(agents: &[SharedAgent]) -> Vec<Box<dyn Connector>> {
        let connector = |provider| {
            let kinds: &[AgentKind] = match provider {
                Provider::Claude => &[AgentKind::Claude],
                // Codex's CLI has a sign-in of its own, for while Hub has none.
                Provider::ChatGpt => &[AgentKind::Hub, AgentKind::Codex],
            };
            let through: Vec<SharedAgent> = kinds
                .iter()
                .filter_map(|kind| agents.iter().find(|agent| detected(agent).kind == *kind).cloned())
                .collect();
            let connector = Self { provider, through, last_read: Cell::new(None), last_refresh: Cell::new(0) };
            (!connector.through.is_empty()).then(|| Box::new(connector) as Box<dyn Connector>)
        };
        Provider::ALL.into_iter().filter_map(connector).collect()
    }

    /// The agent it's read through now, with its adapter.
    fn agent(&self) -> Option<(DetectedAgent, &'static dyn Adapter)> {
        let agents: Vec<DetectedAgent> = self.through.iter().map(detected).collect();
        let agent = reads_through(agents, crate::chatgpt::ACCOUNT.signed_in())?;
        let adapter = agents::adapter(agent.kind)?;
        Some((agent, adapter))
    }

    fn refresh_generation(&self, ctx: &Context<'_>) -> u64 {
        let refresh = ctx.read(|read| read.get::<UsageRefresh>(self.provider.id()));
        refresh.ok().flatten().map_or(0, |refresh| refresh.generation)
    }

    /// When its usage is due to be read again (Unix seconds): now, the first time.
    fn usage_due(&self, refresh: u64, ctx: &Context<'_>) -> i64 {
        let Some((read_at, quiet)) = self.last_read.get() else { return 0 };
        if refresh != self.last_refresh.get() {
            return 0;
        }
        let usage = ctx.read(|read| read.get::<PlanUsage>(self.provider.id())).ok().flatten();
        usage_due(read_at, quiet, usage.as_ref().map(|usage| &usage.status))
    }

    fn read_usage(&self) -> UsageAction {
        let (provider, started) = (self.provider, now());
        let read = self.agent().map_or(Ok(None), |(agent, adapter)| adapter.usage(&agent));
        let quiet = matches!(&read, Ok(None)) || matches!(&read, Ok(Some(update)) if update.windows.is_empty());
        self.last_read.set(Some((started, quiet)));
        match read {
            Ok(Some(update)) => UsageAction::Record { provider, update },
            // The CLI didn't answer the read: it doesn't support it.
            Ok(None) => UsageAction::Unsupported { provider },
            Err(err) => {
                tracing::warn!("Couldn't read the usage of the {} plan: {err:#}", provider.name());
                UsageAction::ReadFailed { provider, error: format!("{err:#}") }
            }
        }
    }

    fn apply_reset(&self, effect: &Effect, ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        let request: ResetRequest = serde_json::from_value(effect.payload.clone())
            .map_err(|err| SyncError::Failed(format!("Unreadable reset request: {err}")))?;
        let pending = ctx.read(|read| read.get::<PlanUsage>(self.provider.id()))?.and_then(|usage| usage.reset_attempt);
        if !pending
            .is_some_and(|attempt| attempt.idempotency_key == request.idempotency_key && attempt.result.is_none())
        {
            return Ok(Outcome::Done);
        }
        let result = match self.agent() {
            Some((agent, adapter)) => adapter.apply_limit_reset(&agent, &request).map_err(|err| format!("{err:#}")),
            None => Err(format!("Nothing is signed in to {}.", self.provider.name())),
        };
        // The same connector serializes reads and redemption. The refreshed
        // usage also wakes threads waiting for the limit to go away.
        ctx.apply(&self.read_usage())?;
        ctx.apply(&UsageAction::ResetFinished {
            provider: self.provider,
            idempotency_key: request.idempotency_key,
            result: result.clone(),
        })?;
        Ok(result.map_or_else(|message| Outcome::Rejected { message }, |()| Outcome::Done))
    }
}

/// Which of `agents` a plan's usage is read through, the first preferred: not
/// Hub while it's signed out of `ChatGPT`, unless there's no other.
fn reads_through(agents: Vec<DetectedAgent>, hub_signed_in: bool) -> Option<DetectedAgent> {
    let reads = |agent: &DetectedAgent| agent.kind != AgentKind::Hub || hub_signed_in;
    let at = agents.iter().position(reads).unwrap_or(0);
    agents.into_iter().nth(at)
}

impl Connector for PlanConnector {
    fn name(&self) -> &str {
        usage::connector(self.provider)
    }

    fn schedule(&self) -> Schedule {
        Schedule { interval: Some(REFRESH), triggers: vec![Trigger::Change(UsageRefresh::KIND)], ..Schedule::default() }
    }

    /// What it's read through is local: it's always there to ask.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let refresh = self.refresh_generation(ctx);
        if self.usage_due(refresh, ctx) > now() {
            return Ok(Vec::new());
        }
        self.last_refresh.set(refresh);
        Ok(vec![Box::new(self.read_usage())])
    }

    /// When its usage is due: at once on start, then every few minutes
    /// (hourly without plan data), or just after one of its windows resets.
    fn next_pull(&self, ctx: &Context<'_>) -> Option<Instant> {
        let seconds = self.usage_due(self.refresh_generation(ctx), ctx).saturating_sub(now());
        Instant::now().checked_add(Duration::from_secs(u64::try_from(seconds).unwrap_or(0)))
    }

    fn push(&self, effect: &Effect, ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        if effect.kind == APPLY_RESET {
            return self.apply_reset(effect, ctx);
        }
        Ok(Outcome::Rejected { message: format!("The {} plan doesn't do {}", self.provider.name(), effect.kind) })
    }
}

/// When usage read at `read_at` is due again (Unix seconds): every few
/// minutes, hourly if `quiet`, or just after a window of `status` (or its
/// limit) resets since, if that's sooner.
fn usage_due(read_at: i64, quiet: bool, status: Option<&UsageStatus>) -> i64 {
    let every = if quiet { QUIET } else { REFRESH };
    let scheduled = read_at.saturating_add(i64::try_from(every.as_secs()).unwrap_or(i64::MAX));
    let reset = status.and_then(|status| {
        let until = status.limited.as_ref().and_then(|limited| limited.until);
        status.windows.iter().filter_map(|window| window.resets_at).chain(until).filter(|at| *at > read_at).min()
    });
    reset.map_or(scheduled, |reset| scheduled.min(reset + AFTER_RESET))
}

/// `offered` with what the agent's files describe: which commands are
/// skills, and the commands and subagents it didn't list.
fn with_files(offered: &mut Capabilities, commands: Vec<SlashCommand>, subagents: Vec<Subagent>) {
    for command in commands {
        match offered.commands.iter_mut().find(|known| known.name == command.name) {
            Some(known) => known.skill |= command.skill,
            None => offered.commands.push(command),
        }
    }
    for subagent in subagents {
        if !offered.subagents.iter().any(|known| known.name == subagent.name) {
            offered.subagents.push(subagent);
        }
    }
}

/// The app's own connectors, beside the agents': git, the sweep of the
/// agents' worktrees, the clean-up of the app's own old files (`crate::storage`),
/// the processes agents start (`crate::processes`), and the people the views show (`ar_profiles`).
pub fn app_connectors(profiles: ar_profiles::Profiles) -> Vec<Box<dyn Connector>> {
    vec![
        Box::new(GitConnector::new(git_content::cache_dir())),
        Box::new(GraphConnector::new(git_content::cache_dir())),
        Box::new(WorkingConnector::new(git_content::cache_dir())),
        Box::new(FetchConnector),
        Box::new(PushConnector),
        Box::new(crate::update::UpdatesConnector::new(crate::data::database().clone())),
        Box::new(ar_tasks::review_delivery::DeliveryConnector),
        Box::new(WorktreeConnector::default()),
        Box::new(crate::storage::StorageConnector::new(crate::data::database().clone(), crate::data::migrated())),
        Box::new(crate::mcp_probe::ProbeConnector::default()),
        Box::new(crate::mcp_probe::SignInConnector),
        Box::new(crate::processes::ProcessConnector::new(crate::data::database().clone())),
        Box::new(crate::checks::ChecksConnector::new(
            crate::data::database().clone(),
            ar_store::settings::cache_dir().join("check-runs"),
        )),
        Box::new(ar_profiles::data::ProfileConnector::new(profiles)),
    ]
}

/// How often the reviews followed are read again with no change seen in their
/// repositories (a branch moved where no folder of it is watched).
const REVIEWS_EVERY: Duration = Duration::from_mins(1);

/// How often the branches of a review on screen are checked, which shows
/// their moves where watching their repository can't (it isn't open, or the
/// system has no watches left).
const ON_SCREEN_EVERY: Duration = Duration::from_secs(2);

/// The reviews on screen, with how many screens show each.
static ON_SCREEN: Mutex<BTreeMap<PullRequestId, usize>> = Mutex::new(BTreeMap::new());

/// Review `id` is on a screen until this is dropped: the git connector checks
/// its branches every [`ON_SCREEN_EVERY`] meanwhile, reading it again only
/// when one moved (two `rev-parse`s a check, and nothing written otherwise).
pub struct OnScreen(PullRequestId);

impl OnScreen {
    pub fn new(id: PullRequestId) -> Self {
        *ON_SCREEN.lock().unwrap_or_else(PoisonError::into_inner).entry(id).or_default() += 1;
        Self(id)
    }
}

impl Drop for OnScreen {
    fn drop(&mut self) {
        let mut shown = ON_SCREEN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = shown.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                shown.remove(&self.0);
            }
        }
    }
}

pub(crate) fn on_screen() -> Vec<PullRequestId> {
    ON_SCREEN.lock().unwrap_or_else(PoisonError::into_inner).keys().copied().collect()
}

/// The tickets on a page, with how many pages show each.
static TASKS_ON_SCREEN: Mutex<BTreeMap<TaskId, usize>> = Mutex::new(BTreeMap::new());

/// Ticket `id` is on a page until this is dropped: the host's connector reads it again every
/// 15 seconds meanwhile if it's a hosted one (and does nothing for a local one).
pub struct OnScreenTask(TaskId);

impl OnScreenTask {
    pub fn new(id: TaskId) -> Self {
        *TASKS_ON_SCREEN.lock().unwrap_or_else(PoisonError::into_inner).entry(id).or_default() += 1;
        Self(id)
    }
}

impl Drop for OnScreenTask {
    fn drop(&mut self) {
        let mut shown = TASKS_ON_SCREEN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = shown.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                shown.remove(&self.0);
            }
        }
    }
}

/// The tickets on a page now.
pub fn tasks_on_screen() -> Vec<TaskId> {
    TASKS_ON_SCREEN.lock().unwrap_or_else(PoisonError::into_inner).keys().copied().collect()
}

/// Git, as the sync engine's connector, and the only part of the app that
/// reads git for what the views show: it reads the folders the app asks for
/// (`ar_store::git_data`), with the branches, tags and the rest of the repos
/// among them (`ar_store::git_refs`), the reviews' branches, pins and merge claims
/// (`ar_tasks::pull_request_git`) and the content of their diffs into a cache
/// (`ar_store::git_content`), on the engine's thread, so the views never run
/// git themselves.
pub struct GitConnector {
    /// Where the content of diffs and files is cached.
    cache: PathBuf,
    /// When it last read every followed review, in this run of the app.
    reviews_read: Cell<Option<Instant>>,
    /// When to check refs for reviews on screen even if no watcher reports a move.
    on_screen_due: Cell<Option<Instant>>,
}

impl GitConnector {
    pub fn new(cache: PathBuf) -> Self {
        Self { cache, reviews_read: Cell::new(None), on_screen_due: Cell::new(None) }
    }

    /// The content the views asked for, read into the cache.
    fn fetch_content(&self, ctx: &Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let mut actions: Vec<Box<dyn Action>> = Vec::new();
        for request in ctx.read(git_content::requests)? {
            if ctx.is_stopping() {
                break;
            }
            let failed = git_content::fetch(&self.cache, &request.root, &request.content).err().map(|err| {
                tracing::warn!("Couldn't read {:?} from git: {err:#}", request.content);
                format!("{err:#}")
            });
            actions.push(Box::new(GitContentAction::Fetched { content: request.content, failed }));
        }
        Ok(actions)
    }

    /// The refs of the repo whose folder is `state`, read with it.
    fn refs(state: &GitState) -> Option<Box<dyn Action>> {
        let refs = match state.info.root.is_some().then(|| ar_repo::refs::read_at(&state.folder)) {
            Some(Ok(refs)) => Some(refs),
            None => None,
            Some(Err(err)) => {
                tracing::warn!("Couldn't read the branches of {}: {err:#}", state.folder.display());
                return None;
            }
        };
        Some(Box::new(ReadRefs { root: state.folder.clone(), refs }))
    }

    /// The histories Repos' panel asked for, read; and those kept for a repo
    /// of `read` (folders just read, as their files or refs changed) read
    /// again from the top when its `HEAD` moved.
    fn histories(read: &[GitState], ctx: &Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let (requests, kept) = ctx.read(|read| Ok((git_history::requests(read)?, git_history::all(read)?)))?;
        let mut actions: Vec<Box<dyn Action>> = Vec::new();
        let mut done = Vec::new();
        let read_it = |root: &Path, of: &HistoryOf, want: usize| {
            git_history::read(root, of, want, &kept, now()).map(Box::new).map_err(|err| {
                tracing::warn!("Couldn't read the history of {} from git: {err:#}", root.display());
                format!("{err:#}")
            })
        };
        for request in requests {
            if ctx.is_stopping() {
                return Ok(actions);
            }
            let (of, root, want) = (request.of(), request.root, request.want);
            let result = read_it(&root, &of, want);
            if result.as_ref().map_or(of.from.is_none(), |history| history.from.is_none()) {
                done.push((root.clone(), of.path.clone()));
            }
            actions.push(Box::new(GitHistoryAction::Read { root, of, want, result }));
        }
        // One that starts at a commit is as it was.
        for held in kept.iter().filter(|held| held.from.is_none()) {
            let followed = read.iter().any(|state| {
                [&state.info.root, &state.info.worktree_of, &Some(state.folder.clone())]
                    .into_iter()
                    .flatten()
                    .any(|folder| git_data::same_path(folder, &held.root))
            });
            if !followed || done.contains(&(held.root.clone(), held.path.clone())) {
                continue;
            }
            if ctx.is_stopping() {
                break;
            }
            if ar_repo::git::Repo::discover(&held.root).is_ok_and(|repo| repo.head() == held.head) {
                continue;
            }
            let of = HistoryOf { path: held.path.clone(), from: None };
            let want = held.commits.len().max(git_history::PAGE);
            let result = read_it(&held.root, &of, want);
            actions.push(Box::new(GitHistoryAction::Read { root: held.root.clone(), of, want, result }));
        }
        Ok(actions)
    }

    /// The reviews asked for (pinned, or read again), the merge claims
    /// checked, and the followed reviews read again where their branches
    /// moved: in a repository of `read` (folders just read, as their files
    /// or refs changed), on screen, or any every minute.
    fn reviews(&self, read: &[GitState], ctx: &Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let started = now();
        let (tasks, book) = ctx.read(|read| Ok((ar_tasks::data::load(read)?, pull_request_git::book(read)?)))?;
        let mut actions: Vec<Box<dyn Action>> = Vec::new();
        let mut done = Vec::new();
        // The reviews pinned now, as they will be: the claims about them waited for it.
        let mut pinned_now: HashMap<PullRequestId, PullRequest> = HashMap::new();
        for request in ctx.read(pull_request_git::requests)? {
            let Some(review) = tasks.review(request.review) else { continue };
            if ctx.is_stopping() {
                return Ok(actions);
            }
            done.push(review.id);
            actions.push(if let Some(asked) = &request.pin {
                match pull_request_git::pin(review, asked, &self.cache, started) {
                    Ok(pull_request_git::Pinned { git, snapshot, texts }) => {
                        tracing::info!("Pinned pull request {}", review.id);
                        if let Some(pinned) = pull_request_git::pinned_as(review, asked.ask, &snapshot.0) {
                            pinned_now.insert(review.id, pinned);
                        }
                        let (git, snapshot) = (Box::new(git), Box::new(snapshot));
                        Box::new(PullRequestGitAction::Pinned { git, snapshot, texts, ask: asked.ask })
                    }
                    Err(error) => {
                        tracing::info!("Couldn't pin pull request {}: {error}", review.id);
                        Box::new(PullRequestGitAction::PinFailed { review: review.id, error, ask: asked.ask })
                    }
                }
            } else {
                let git = pull_request_git::read(review, book.get(review.id), &self.cache, started);
                Box::new(PullRequestGitAction::read(review, git, request.at))
            });
        }
        for claim in book.claims.iter().filter(|claim| claim.outcome.is_none()) {
            let review = match &claim.of {
                pull_request_git::Claimed::Review { review } => {
                    pinned_now.get(review).or_else(|| tasks.review(*review))
                }
                pull_request_git::Claimed::Work { .. } => None,
            };
            // A claim about a review waiting on its pin waits too.
            let Some(outcome) = pull_request_git::check(claim, review) else { continue };
            tracing::info!("Checked the merge of {:?} as {}: {outcome:?}", claim.of, claim.commit);
            actions.push(Box::new(PullRequestGitAction::Checked { claim: claim.id.clone(), outcome }));
        }
        let all = self.reviews_read.get().is_none_or(|at| at.elapsed() + Duration::from_secs(1) >= REVIEWS_EVERY);
        let moved = |review: &PullRequest| {
            review.repo.as_deref().is_some_and(|repo| {
                read.iter().any(|state| {
                    [&state.info.root, &state.info.worktree_of]
                        .into_iter()
                        .flatten()
                        .any(|folder| git_data::same_path(folder, repo))
                })
            })
        };
        let shown = on_screen();
        for review in pull_request_git::followed(&tasks) {
            if done.contains(&review.id) || !(all || moved(review) || shown.contains(&review.id)) {
                continue;
            }
            if ctx.is_stopping() {
                return Ok(actions);
            }
            let kept = book.get(review.id);
            if kept.is_some_and(|kept| pull_request_git::current(review, kept, pull_request_git::tips(review).as_ref()))
            {
                continue;
            }
            let git = pull_request_git::read(review, kept, &self.cache, started);
            actions.push(Box::new(PullRequestGitAction::read(review, git, started)));
        }
        if all {
            self.reviews_read.set(Some(Instant::now()));
            git_content::prune(&self.cache, git_content::KEEP);
        }
        Ok(actions)
    }
}

impl Connector for GitConnector {
    fn name(&self) -> &str {
        git_data::CONNECTOR
    }

    fn schedule(&self) -> Schedule {
        Schedule {
            interval: Some(REVIEWS_EVERY),
            triggers: vec![
                Trigger::Change(GitRequest::KIND),
                Trigger::Change(ContentRequest::KIND),
                Trigger::Change(HistoryRequest::KIND),
                Trigger::Change(PullRequestGitRequest::KIND),
                Trigger::Change(MergeClaim::KIND),
            ],
            ..Schedule::default()
        }
    }

    /// Soon while a review is on screen, to follow its branches.
    fn next_pull(&self, _: &Context<'_>) -> Option<Instant> {
        let deadline = (!on_screen().is_empty())
            .then(|| self.on_screen_due.get().unwrap_or_else(|| Instant::now() + ON_SCREEN_EVERY));
        self.on_screen_due.set(deadline);
        deadline
    }

    /// Git is local: it's always there to ask.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let started = now();
        let requests = ctx.read(git_data::requests)?;
        let repos = if requests.is_empty() { Vec::new() } else { ctx.read(ar_data::settings::read)?.repos };
        let mut actions: Vec<Box<dyn Action>> = Vec::new();
        let mut read = Vec::new();
        for request in requests {
            if ctx.is_stopping() {
                break;
            }
            let state = git_data::read_folder(&request.folder, started);
            read.push(state.clone());
            if repos.contains(&request.folder) {
                actions.extend(Self::refs(&state));
            }
            actions.push(Box::new(GitAction::Read { state: Box::new(state), asked_at: started }));
        }
        actions.extend(self.fetch_content(ctx)?);
        actions.extend(Self::histories(&read, ctx)?);
        actions.extend(self.reviews(&read, ctx)?);
        self.on_screen_due.set(None);
        Ok(actions)
    }

    /// Carries out what the app queued for git: removing a thread's worktree
    /// (checked again first, and for the app's own, only while its thread is
    /// still done). What happened is recorded for the thread, with the
    /// repo's folder read again; work that keeps it isn't a failure.
    fn push(&self, effect: &Effect, ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        if effect.kind != git_data::REMOVE_WORKTREE {
            return Ok(Outcome::Rejected { message: format!("Git doesn't do {}", effect.kind) });
        }
        let mut request: git_data::RemoveWorktree = serde_json::from_value(effect.payload.clone())
            .map_err(|err| SyncError::Failed(format!("Unreadable request: {err}")))?;
        // The thread's ticket may have been settled since the app asked; one
        // that's done wants its work landed, and says where its reviews merged it.
        if request.auto && !request.thread.is_empty() {
            let closed = ctx.read(|read| Ok(closed(&ar_tasks::data::load(read)?, &request.thread)))?;
            request.settled |= closed.is_some();
            if let Some(closed) = closed.filter(|closed| closed.done) {
                request.ticket_done = true;
                request.also_landed_in = closed.merged;
            }
        }
        // A server its thread ran there, stopped with it, keeps it busy until it has ended.
        let stopping = ctx.read(|read| processes::live_in(read, &request.folder))?;
        if stopping.iter().any(|process| process.status == processes::Status::Stopping) {
            let message = "Waiting for the processes in it to stop".to_owned();
            return Ok(Outcome::RetryAfter { delay: Duration::from_secs(2), message });
        }
        let folder = request.folder.display().to_string();
        let result = if ctx.read(|read| git_data::still_wanted(read, &request))? {
            git_data::remove_worktree(&request, now()).map(|main| main.map(Box::new))
        } else {
            Err(NotRemoved::Failed("A thread works in it again".into()))
        };
        // The agent that locked it is on its way out: its session was ended when the thread
        // was done with it, and it's let go once the process has exited.
        if request.auto && matches!(result, Err(NotRemoved::Held)) {
            let message = "Waiting for the agent in it to end".to_owned();
            return Ok(Outcome::RetryAfter { delay: Duration::from_secs(3), message });
        }
        match &result {
            Ok(_) => tracing::info!(folder, thread = request.thread, auto = request.auto, "Removed a worktree"),
            Err(err) => tracing::info!(folder, thread = request.thread, "Kept a worktree: {err}"),
        }
        let failed = match &result {
            Err(NotRemoved::Failed(message)) if !request.auto => Some(message.clone()),
            _ => None,
        };
        ctx.apply(&GitAction::Removed { thread: request.thread, folder: request.folder, result })?;
        Ok(failed.map_or(Outcome::Done, |message| Outcome::Rejected { message }))
    }
}

/// How long after a repo's graph was read the next one, from commits moved since, is.
const GRAPH_EVERY: Duration = Duration::from_secs(2);

/// How often the graphs and the search look whether something else is asked of them, while either runs.
const GRAPH_TURN: Duration = Duration::from_millis(20);

/// The repos' commit graphs (`ar_store::git_graph`), read as Repos asks, and
/// the search of their commits (`ar_store::git_search`). Apart
/// from [`GitConnector`]: the first page of a very long history can take git
/// seconds, which nothing else should wait for. The search has a thread of its
/// own, so neither waits for the other.
pub struct GraphConnector {
    /// Where the pages go, with the rest of git's content.
    cache: PathBuf,
    /// When each repo's graph was last read, and the tips of the graph before
    /// that one, whose pages go once another takes its place.
    read: RefCell<HashMap<PathBuf, (Instant, Option<String>)>>,
    /// When the next one put off is due.
    due: Cell<Option<Instant>>,
}

impl GraphConnector {
    pub fn new(cache: PathBuf) -> Self {
        Self { cache, read: RefCell::default(), due: Cell::new(None) }
    }

    /// Notes that `request` was answered with `graph` in place of `kept`, and
    /// drops the pages from before `kept`: a view may still show that one.
    fn note(&self, graph: &git_graph::GitGraph, kept: Option<git_graph::GitGraph>) {
        let mut read = self.read.borrow_mut();
        let before = read.remove(&graph.root).and_then(|(_, before)| before);
        let replaced = kept.map(|kept| kept.tips).filter(|tips| *tips != graph.tips);
        let before = if replaced.is_some() {
            if let Some(before) = before.filter(|before| *before != graph.tips) {
                git_graph::forget(&self.cache, &before);
            }
            replaced
        } else {
            before
        };
        read.insert(graph.root.clone(), (Instant::now(), before));
    }

    /// Reads the graphs asked for.
    fn graphs(&self, ctx: &Context<'_>) -> Result<(), SyncError> {
        self.due.set(None);
        for request in ctx.read(git_graph::requests)? {
            let kept = ctx.read(|read| git_graph::graph(read, &request.root))?;
            // More of the same graph is read at once; another waits its turn, as agents commit often.
            if kept.as_ref().is_some_and(|kept| kept.tips != request.tips)
                && let Some((at, _)) = self.read.borrow().get(&request.root)
                && at.elapsed() < GRAPH_EVERY
            {
                let due = *at + GRAPH_EVERY;
                self.due.set(Some(self.due.get().map_or(due, |other| other.min(due))));
                continue;
            }
            let started = Instant::now();
            let read = git_graph::read(&self.cache, &request, kept.as_ref(), now(), &|| ctx.is_stopping());
            if ctx.is_stopping() {
                break;
            }
            let result = match read {
                Ok(graph) => {
                    tracing::debug!(commits = graph.commits, took = ?started.elapsed(), "Read a graph");
                    self.note(&graph, kept);
                    Ok(graph)
                }
                Err(err) => {
                    tracing::warn!("Couldn't read the graph of {} from git: {err:#}", request.root.display());
                    Err(format!("{err:#}"))
                }
            };
            // At once, rather than with the other repos'.
            ctx.apply(&GraphAction::Read { request, result })?;
        }
        Ok(())
    }
}

/// Runs the search that waits, if one does, and any asked for by the time it's
/// done. One the view no longer wants is stopped with its git process.
fn search_commits(ctx: &Context<'_>) -> Result<(), SyncError> {
    while !ctx.is_stopping()
        && let Some(asked) = ctx.read(git_search::waiting)?.into_iter().next()
    {
        let started = Instant::now();
        let running = Running::default();
        let result = std::thread::scope(|scope| {
            let search = scope.spawn(|| git_search::read(&asked, &running));
            while !search.is_finished() {
                let wanted = || ctx.read(|read| git_search::is_wanted(read, &asked)).unwrap_or(false);
                if ctx.is_stopping() || !wanted() {
                    running.stop();
                }
                std::thread::sleep(GRAPH_TURN);
            }
            search.join().unwrap_or_else(|_| Err(anyhow::anyhow!("The search panicked")))
        });
        let took = started.elapsed();
        let result = match result {
            Ok(Some(found)) => {
                tracing::debug!(by = ?asked.by, commits = found.commits.len(), ?took, "Searched the commits");
                Ok(found)
            }
            Ok(None) => {
                tracing::debug!(by = ?asked.by, ?took, "Stopped a search of the commits");
                continue;
            }
            Err(err) => {
                tracing::warn!("Couldn't search the commits of {}: {err:#}", asked.root.display());
                Err(format!("{err:#}"))
            }
        };
        ctx.apply(&SearchAction::Read { asked, result })?;
    }
    Ok(())
}

impl Connector for GraphConnector {
    fn name(&self) -> &str {
        git_graph::CONNECTOR
    }

    /// An interval, for the pull it starts with: a request left from the last
    /// run triggers nothing.
    fn schedule(&self) -> Schedule {
        Schedule {
            interval: Some(Duration::from_hours(1)),
            triggers: vec![Trigger::Change(GraphRequest::KIND), Trigger::Change(GitSearch::KIND)],
            ..Schedule::default()
        }
    }

    fn next_pull(&self, _: &Context<'_>) -> Option<Instant> {
        self.due.get()
    }

    /// Git is local: it's always there to ask.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let ctx = &*ctx;
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let searches = scope.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    search_commits(ctx)?;
                    std::thread::sleep(GRAPH_TURN);
                }
                Ok(())
            });
            // The graphs go on while a search runs, and a search asked for as a graph is read starts at once.
            loop {
                let read = self.graphs(ctx);
                let searching = || ctx.read(git_search::waiting).is_ok_and(|waiting| !waiting.is_empty());
                if read.is_err() || ctx.is_stopping() || !searching() {
                    done.store(true, Ordering::Release);
                }
                read?;
                if searches.is_finished() {
                    return searches
                        .join()
                        .unwrap_or_else(|_| Err(SyncError::Failed("A search of the commits panicked".into())));
                }
                std::thread::sleep(GRAPH_TURN);
            }
        })?;
        Ok(Vec::new())
    }

    fn push(&self, effect: &Effect, _ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Rejected { message: format!("The graph doesn't do {}", effect.kind) })
    }
}

/// How long after what isn't committed in a repo was read the next read is, at
/// least: longer where reading it takes long, so it's a small part of the time.
const WORKING_EVERY: Duration = Duration::from_secs(2);
const WORKING_REST: u32 = 10;
const WORKING_AT_MOST: Duration = Duration::from_mins(1);

/// What isn't committed in the repos (`ar_store::git_working`), read while Repos
/// shows it. Apart from the other git connectors: it's read as often as agents
/// write files, and a large repo can take git a while.
pub struct WorkingConnector {
    /// Where the diff of the file open goes, with the rest of git's content.
    cache: PathBuf,
    /// When each repo may be read again, and the file whose diff was read last.
    read: RefCell<HashMap<PathBuf, (Instant, Option<git_working::OpenFile>)>>,
    /// When the next one put off is due.
    due: Cell<Option<Instant>>,
}

impl WorkingConnector {
    pub fn new(cache: PathBuf) -> Self {
        Self { cache, read: RefCell::default(), due: Cell::new(None) }
    }

    fn answer(&self, request: WorkingRequest, ctx: &Context<'_>) -> Result<(), SyncError> {
        let now = Instant::now();
        let last = self.read.borrow().get(&request.root).cloned();
        let rest = last.as_ref().map(|(until, _)| *until).filter(|until| *until > now);
        // A file just opened doesn't wait.
        let opened = last.is_none_or(|(_, file)| file != request.file);
        if let Some(file) = request.file.as_ref().filter(|_| opened || rest.is_none()) {
            let kept = ctx.read(|read| git_working::diff(read, &request.root))?;
            let result = git_working::read_diff(&self.cache, &request.root, file, kept.as_ref());
            ctx.apply(&WorkingAction::Diff { root: request.root.clone(), file: file.clone(), result })?;
        }
        if let Some(until) = rest {
            self.read.borrow_mut().insert(request.root, (until, request.file));
            self.due.set(Some(self.due.get().map_or(until, |other| other.min(until))));
            return Ok(());
        }
        let result = git_working::read(&request.root).map_err(|err| {
            tracing::warn!("Couldn't read what isn't committed in {}: {err:#}", request.root.display());
            format!("{err:#}")
        });
        let took = now.elapsed();
        tracing::debug!(root = %request.root.display(), ?took, "Read what isn't committed");
        let until = Instant::now() + (took * WORKING_REST).clamp(WORKING_EVERY, WORKING_AT_MOST);
        self.read.borrow_mut().insert(request.root.clone(), (until, request.file.clone()));
        ctx.apply(&WorkingAction::Read { request, result })?;
        Ok(())
    }
}

impl Connector for WorkingConnector {
    fn name(&self) -> &str {
        git_working::CONNECTOR
    }

    /// An interval, for the pull it starts with: a request left from the last
    /// run triggers nothing.
    fn schedule(&self) -> Schedule {
        Schedule {
            interval: Some(Duration::from_hours(1)),
            triggers: vec![Trigger::Change(WorkingRequest::KIND)],
            ..Schedule::default()
        }
    }

    fn next_pull(&self, _: &Context<'_>) -> Option<Instant> {
        self.due.get()
    }

    /// Git is local: it's always there to ask.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        self.due.set(None);
        for request in ctx.read(git_working::requests)? {
            if ctx.is_stopping() {
                break;
            }
            self.answer(request, ctx)?;
        }
        Ok(Vec::new())
    }

    fn push(&self, effect: &Effect, _ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Rejected { message: format!("Uncommitted changes don't do {}", effect.kind) })
    }
}

/// How many remotes are fetched at a time.
const FETCHES: usize = 8;

/// Fetches the remotes Repos asks for (`ar_store::git_fetch`). Apart from the other git
/// connectors, and each remote on a thread of its own, so one that hangs holds up nothing.
pub struct FetchConnector;

impl Connector for FetchConnector {
    fn name(&self) -> &str {
        git_fetch::CONNECTOR
    }

    /// An interval, for the pull it starts with: a request left from the last
    /// run triggers nothing.
    fn schedule(&self) -> Schedule {
        Schedule {
            interval: Some(Duration::from_hours(1)),
            triggers: vec![Trigger::Change(FetchRequest::KIND)],
            ..Schedule::default()
        }
    }

    /// Git is there to ask; whether a remote answers is each fetch's to say.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    /// Goes on until nothing waits, starting what's asked for meanwhile.
    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let ctx = &*ctx;
        std::thread::scope(|scope| {
            let mut running = HashMap::new();
            loop {
                let ended: Vec<_> = running
                    .extract_if(|_, fetch: &mut std::thread::ScopedJoinHandle<'_, _>| fetch.is_finished())
                    .collect();
                for (_, fetch) in ended {
                    fetch.join().unwrap_or_else(|_| Err(SyncError::Failed("A fetch panicked".into())))?;
                }
                let requests = if ctx.is_stopping() { Vec::new() } else { ctx.read(git_fetch::requests)? };
                for FetchRequest { root, remotes } in requests {
                    for remote in remotes {
                        let of = (root.clone(), remote);
                        if running.len() < FETCHES && !running.contains_key(&of) {
                            let (root, remote) = of.clone();
                            running.insert(of, scope.spawn(move || fetch(root, remote, ctx)));
                        }
                    }
                }
                if running.is_empty() {
                    return Ok(Vec::new());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    }

    fn push(&self, effect: &Effect, _ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Rejected { message: format!("Fetching doesn't do {}", effect.kind) })
    }
}

/// Fetches `remote` of the repo at `root` and records how it went; nothing when the app quits
/// first, which leaves the request for the next start.
fn fetch(root: PathBuf, remote: String, ctx: &Context<'_>) -> Result<(), SyncError> {
    let started = Instant::now();
    let Some(result) = git_fetch::fetch(&root, &remote, git_fetch::LIMIT, &|| ctx.is_stopping()) else {
        return Ok(());
    };
    match &result {
        Ok(_) => tracing::debug!(root = %root.display(), remote, took = ?started.elapsed(), "Fetched"),
        // In our words: git's can hold the address, with a password in it.
        Err(why) => tracing::info!(root = %root.display(), remote, "Didn't fetch: {why}"),
    }
    ctx.apply(&FetchAction::Fetched { root, remote, result })?;
    Ok(())
}

/// The longest a push may take: it sends all the work's objects.
const PUSH_LIMIT: Duration = Duration::from_mins(5);

/// Pushes the branch of a pull request the operator publishes to GitHub (`ar_tasks::hosted::publish`),
/// and does nothing else: this is the only place the app pushes. Apart from the other git
/// connectors, so a slow push holds up nothing.
pub struct PushConnector;

impl Connector for PushConnector {
    fn name(&self) -> &str {
        publish::GIT_PUSH
    }

    fn schedule(&self) -> Schedule {
        Schedule::default()
    }

    /// Git is there to ask; whether the remote answers is each push's to say.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, _: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        Ok(Vec::new())
    }

    fn push(&self, effect: &Effect, ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        let rejected = |message: String| Ok(Outcome::Rejected { message });
        if effect.kind != publish::BRANCH_PUSH {
            return rejected(format!("Pushing doesn't do {}", effect.kind));
        }
        let Ok(push) = serde_json::from_value::<publish::BranchPush>(effect.payload.clone()) else {
            return rejected("Unreadable request".into());
        };
        if let Some(why) = ctx.read(|read| publish::refusal(read, &push.target))? {
            return rejected(why);
        }
        let Ok(repo) = ar_repo::git::Repo::discover(&push.repo) else {
            return rejected(format!("{} isn't a Git repository", push.repo.display()));
        };
        let keep_base = ar_repo::pinned::base_ref(&push.target.review.key());
        let ask = ar_repo::push::Ask {
            branch: &push.branch,
            commit: &push.head,
            base: &push.base,
            merge_base: &push.merge_base,
            keep_base: &keep_base,
        };
        let ours = |url: &str| ar_profiles::repository_at(url).as_ref() == Some(&push.target.scope);
        let run = |command: &mut std::process::Command| {
            ar_agents::supervisor::run_command(command, PUSH_LIMIT, || ctx.is_stopping())
        };
        match ar_repo::push::push(&repo, &ask, &ours, &run) {
            Ok(hunks) => {
                tracing::info!(branch = push.branch, "Pushed the branch of pull request {}", push.target.review);
                match ctx.apply_effect(effect, &publish::PublishAction::Pushed { push, hunks }) {
                    // It was closed, say, as it was pushed.
                    Err(ar_data::Error::Refused(why)) => rejected(why.to_string()),
                    applied => applied.map(|()| Outcome::Done).map_err(Into::into),
                }
            }
            Err(why) => {
                tracing::info!(branch = push.branch, "Didn't push the branch of {}: {why:?}", push.target.review);
                match why {
                    ar_repo::push::Failed::Unreachable(why) => Err(SyncError::Failed(why)),
                    ar_repo::push::Failed::Refused(why) => rejected(why),
                }
            }
        }
    }
}

/// Whether thread `thread`'s ticket is done or cancelled: its work is settled.
fn settled(tasks: &ar_tasks::Tasks, thread: &str) -> bool {
    closed(tasks, thread).is_some()
}

/// How the ticket thread `thread` executes was closed.
struct Closed {
    /// Done, rather than cancelled.
    done: bool,
    /// The commits its merged reviews recorded.
    merged: Vec<String>,
}

/// How thread `thread`'s ticket was closed, if it was.
fn closed(tasks: &ar_tasks::Tasks, thread: &str) -> Option<Closed> {
    let task = tasks.all().find(|task| {
        !task.status.is_open() && task.threads.executing.as_ref().is_some_and(|executing| executing.id == thread)
    })?;
    let merged = tasks
        .reviews_of(task.id)
        .into_iter()
        .filter_map(|review| review.request.merged.as_ref().map(|merged| merged.commit.clone()))
        .collect();
    Some(Closed { done: task.status == ar_tasks::Status::Done, merged })
}

/// How often the agents' worktrees are swept while the app runs, after the sweep at its start.
const SWEEP_EVERY: Duration = Duration::from_hours(24);

/// The agents' worktrees, as the sync engine's connector: it sweeps every
/// repo's at the start and once a day, and a repo's when the user asks
/// (`ar_store::worktree_sweep`), removing those no thread needs through the
/// git connector's outbox and measuring what's left. And the folders made to
/// run pull requests in (`ar_tasks::code`), which go as soon as those are over.
#[derive(Default)]
pub struct WorktreeConnector {
    /// When it last swept every repo, in this run of the app.
    swept_all: Cell<Option<i64>>,
    /// The folders of pull requests that are over but hold something, looked at again with the next sweep of all.
    kept: RefCell<HashSet<PullRequestId>>,
}

impl WorktreeConnector {
    /// Removes the folders made for pull requests that are over, once what runs there has ended.
    fn remove_copies(&self, ctx: &Context<'_>) -> Result<(), SyncError> {
        let over = ctx.read(code::over)?;
        self.kept.borrow_mut().retain(|id| over.iter().any(|copy| copy.review == *id));
        for copy in over {
            if ctx.is_stopping() {
                break;
            }
            if self.kept.borrow().contains(&copy.review) {
                continue;
            }
            if !ctx.read(|read| processes::live_in(read, &copy.folder))?.is_empty() {
                ctx.apply(&CopyAction::Stop { copy: copy.clone() })?;
                // One that hadn't started ended with that. The end of any other brings this back.
                if !ctx.read(|read| processes::live_in(read, &copy.folder))?.is_empty() {
                    continue;
                }
            }
            let folder = copy.folder.display().to_string();
            match ar_repo::worktree::remove_checkout_of(&copy.folder, &copy.commit) {
                Ok(()) => {
                    tracing::info!(folder, "Removed the folder pull request {} ran in", copy.review);
                    ctx.apply(&CopyAction::Removed { copy })?;
                }
                Err(why) => {
                    tracing::info!(folder, "Kept the folder pull request {} ran in: {why}", copy.review);
                    self.kept.borrow_mut().insert(copy.review);
                }
            }
        }
        Ok(())
    }
}

impl Connector for WorktreeConnector {
    fn name(&self) -> &str {
        worktree_sweep::CONNECTOR
    }

    fn schedule(&self) -> Schedule {
        Schedule {
            interval: Some(SWEEP_EVERY),
            triggers: vec![
                Trigger::Change(SweepRequest::KIND),
                Trigger::Change(PullRequest::KIND),
                Trigger::Change(processes::Process::KIND),
            ],
            ..Schedule::default()
        }
    }

    /// The worktrees are local: always there to sweep.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let started = now();
        let mut repos: Vec<_> = ctx.read(worktree_sweep::requests)?.into_iter().map(|request| request.repo).collect();
        let every = SWEEP_EVERY.as_secs().cast_signed();
        let all = self.swept_all.get().is_none_or(|at| started - at >= every - 60);
        if all {
            self.kept.borrow_mut().clear();
        }
        self.remove_copies(ctx)?;
        if repos.is_empty() && !all {
            return Ok(Vec::new());
        }
        if all {
            for repo in ctx.read(ar_data::settings::read)?.repos {
                if !repos.contains(&repo) {
                    repos.push(repo);
                }
            }
        }
        let (threads, tasks) = ctx.read(|read| Ok((thread_data::all(read)?, ar_tasks::data::load(read)?)))?;
        let settled = |thread: &str| settled(&tasks, thread);
        let mut actions: Vec<Box<dyn Action>> = Vec::new();
        for repo in repos {
            if ctx.is_stopping() {
                return Ok(actions);
            }
            // Not a repository (such as the chats with no repo): nothing to sweep.
            let planned = ar_repo::git::main_checkout(&repo).map_or_else(Vec::new, |main| {
                let owners = |folder: &Path| worktree_sweep::owners_among(&threads, settled, folder);
                worktree_sweep::plan(&main, owners, SystemTime::now())
            });
            actions.push(Box::new(worktree_sweep::swept(&repo, planned, started)));
        }
        if all {
            self.swept_all.set(Some(started));
        }
        Ok(actions)
    }

    fn push(&self, effect: &Effect, _ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Rejected { message: format!("The worktree sweep doesn't do {}", effect.kind) })
    }
}

#[cfg(test)]
mod tests {
    use ar_agents::usage::UsageWindow;
    use ar_agents::{AgentKind, Source};
    use ar_repo::search::By;

    use super::*;

    #[test]
    fn usage_is_read_every_few_minutes_hourly_when_quiet_and_just_after_a_reset() {
        let read_at = 1_000_000;
        assert_eq!(usage_due(read_at, false, None), read_at + 300);
        assert_eq!(usage_due(read_at, true, None), read_at + 3600);
        let mut status = UsageStatus::new(Provider::Claude);
        status.windows.push(UsageWindow {
            id: "five_hour".into(),
            label: "5-hour".into(),
            used_percent: 100.,
            resets_at: Some(read_at + 60),
        });
        assert_eq!(usage_due(read_at, false, Some(&status)), read_at + 75);
        // A reset before the read is behind it.
        status.windows[0].resets_at = Some(read_at - 60);
        assert_eq!(usage_due(read_at, false, Some(&status)), read_at + 300);
    }

    #[test]
    fn chatgpts_usage_is_read_through_hub_or_codex_while_hub_is_signed_out() {
        let through = |kinds: &[AgentKind], signed_in| {
            reads_through(kinds.iter().copied().map(DetectedAgent::missing).collect(), signed_in)
                .map(|agent| agent.kind)
        };
        let both = [AgentKind::Hub, AgentKind::Codex];
        assert_eq!(through(&both, true), Some(AgentKind::Hub));
        assert_eq!(through(&both, false), Some(AgentKind::Codex));
        // Alone and signed out, Hub says there's nothing, which clears what was there.
        assert_eq!(through(&[AgentKind::Hub], false), Some(AgentKind::Hub));
        assert_eq!(through(&[AgentKind::Codex], true), Some(AgentKind::Codex));
        // One connector a plan, whichever agents run on it.
        let shared = |kinds: &[AgentKind]| -> Vec<SharedAgent> {
            kinds.iter().map(|kind| Arc::new(DetectedAgent::missing(*kind).into())).collect()
        };
        let names = |kinds: &[AgentKind]| -> Vec<String> {
            PlanConnector::all(&shared(kinds)).iter().map(|connector| connector.name().to_owned()).collect()
        };
        assert_eq!(names(&AgentKind::ALL), ["claude-plan", "chatgpt-plan"]);
        assert_eq!(names(&[AgentKind::Codex]), ["chatgpt-plan"]);
    }

    #[test]
    fn the_files_say_which_commands_are_skills() {
        let command = |name: &str, skill| SlashCommand {
            name: name.into(),
            description: String::new(),
            argument_hint: None,
            skill,
            source: Source::User,
        };
        let mut offered = Capabilities { commands: vec![command("notes", false)], ..Capabilities::default() };
        with_files(&mut offered, vec![command("notes", true), command("tidy", true)], Vec::new());
        let commands: Vec<_> = offered.commands.iter().map(|c| (c.name.as_str(), c.skill)).collect();
        assert_eq!(commands, [("notes", true), ("tidy", true)]);
    }

    #[test]
    fn only_the_search_asked_for_last_is_answered_and_graphs_are_read_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("demo");
        std::fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            let git = std::process::Command::new("git").arg("-C").arg(&root).args(args).status().unwrap();
            assert!(git.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one").unwrap();
        git(&["add", "-A"]);
        let who = ["-c", "user.name=Ada", "-c", "user.email=ada@example.com", "-c", "commit.gpgsign=false"];
        git(&[&who[..], &["commit", "-qm", "Start"]].concat());

        let hub = Arc::new(ar_data::Hub::in_memory().unwrap());
        let connector = GraphConnector::new(dir.path().join("cache"));
        let engine = ar_data::sync::Engine::start(&hub, vec![Box::new(connector)]).unwrap();
        let app = ar_data::Actor::App;
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !done() {
                assert!(started.elapsed() < Duration::from_secs(20), "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let kept = || hub.read(|read| git_search::search(read, &root)).unwrap();
        for n in 0..20 {
            let ask =
                |query: &str, by| SearchAction::Ask { root: root.clone(), query: query.into(), by, tips: "a".into() };
            hub.apply(&app, &ask("a.t", By::Path)).unwrap();
            // Before it's begun, or as it runs.
            std::thread::sleep(Duration::from_millis(n * 2));
            hub.apply(&app, &ask("start", By::Text)).unwrap();
            until("the search is answered", &|| kept().is_some_and(|kept| !kept.waiting));
            let kept = kept().unwrap();
            assert_eq!((kept.query.as_str(), kept.failed.as_deref()), ("start", None));
            let commits = kept.found.unwrap().commits;
            assert_eq!((commits.len(), commits[0].path.as_str()), (1, ""));
        }
        let graph = GraphAction::Ask { root: root.clone(), tips: "a".into(), want: 1, until: None };
        hub.apply(&app, &graph).unwrap();
        until("the graph is read", &|| hub.read(|read| git_graph::graph(read, &root)).unwrap().is_some());
        engine.shutdown();
    }

    /// The review views and the review and task tools read git only through
    /// the store: no `git` process starts from them. The git connector here is
    /// the only caller of what reads git for reviews.
    #[test]
    fn only_the_git_connector_reads_git_for_reviews() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut sources: Vec<PathBuf> = Vec::new();
        let mut folders = vec![root.join("src/ui/pull_request")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    sources.push(path);
                }
            }
        }
        sources.extend(
            [
                "src/pull_requests.rs",
                "src/tasks.rs",
                "src/ui/tasks.rs",
                "src/ui/board.rs",
                "src/ui/tickets_view.rs",
                "src/ui/hover_card.rs",
                "src/ui/task_detail.rs",
                "src/ui/lightbox.rs",
                "src/ui/repo_history.rs",
                "src/ui/repo_graph.rs",
                "src/ui/repo_branches.rs",
                "src/ui/repo_commit.rs",
                "src/ui/repo_diff.rs",
                "src/ui/repo_working.rs",
                "src/ui/repo_fetch.rs",
                "src/ui/repo_links.rs",
                "src/ui/repo_search.rs",
                "src/ui/repo_tabs.rs",
                "src/ui/repos.rs",
                "crates/ar-tasks/src/data.rs",
                "crates/ar-tasks/src/pull_request.rs",
                "crates/ar-tasks/src/reviews.rs",
                "crates/ar-tasks/src/review_delivery.rs",
                "crates/ar-tasks/src/tasks.rs",
            ]
            .map(|path| root.join(path)),
        );
        let git = [
            "Command::new",
            "std::process",
            "Repo::",
            "WorkspaceInfo::of",
            "Changes::of",
            "pinned::pin",
            "pinned::text",
            "pinned::keep",
            "pinned::changes",
            "pinned::branch_landed",
            "pinned::review_range",
            "git_content::fetch",
            "git_content::range",
            "git_history::read(",
            "git_graph::read(",
            "git_search::read(",
            "git_working::read",
            "git_fetch::fetch(",
            "refs::read",
            "all_worktrees(",
            "pull_request_git::read(",
            "pull_request_git::pin(",
            "pull_request_git::check(",
            "pull_request_git::tips(",
        ];
        for path in &sources {
            let text = std::fs::read_to_string(path).unwrap();
            // Tests set up their repositories with git.
            let code = text.split("#[cfg(test)]").next().unwrap();
            for call in git {
                assert!(!code.contains(call), "{} calls {call}", path.display());
            }
        }
        // Of the app, only this connector calls what reads git for reviews.
        let mut stack = vec![root.join("src")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") && !path.ends_with("src/connectors.rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    for call in [
                        "pull_request_git::read(",
                        "pull_request_git::pin(",
                        "pull_request_git::check(",
                        "git_content::fetch(",
                        "git_history::read(",
                        "git_graph::read(",
                        "git_search::read(",
                        "git_working::read",
                        "git_fetch::fetch(",
                        "refs::read",
                    ] {
                        assert!(!text.contains(call), "{} calls {call}", path.display());
                    }
                }
            }
        }
    }

    /// What a sweep would do with a copy of a real repository, its worktrees
    /// linked to the copy, given a copy of the app's database: it says, and
    /// removes nothing. `AR_SWEEP_REPO` is the copy, `AR_SWEEP_AS` the path of
    /// the repository it copies (the threads' folders are there) and
    /// `AR_SWEEP_DB` the database's copy.
    #[test]
    #[ignore = "plans a sweep of a copy given in the environment"]
    #[allow(clippy::print_stdout)]
    fn plans_a_sweep_of_a_copy() {
        use ar_store::worktree_sweep::{Reason, Verdict};
        let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
        let (repo, real) = (var("AR_SWEEP_REPO").canonicalize().unwrap(), var("AR_SWEEP_AS"));
        let hub = ar_data::Hub::open(&var("AR_SWEEP_DB")).unwrap();
        let (threads, tasks) = hub.read(|read| Ok((thread_data::all(read)?, ar_tasks::data::load(read)?))).unwrap();
        let owners = |folder: &Path| {
            let real = real.join(folder.strip_prefix(&repo).unwrap());
            worktree_sweep::owners_among(&threads, |thread| settled(&tasks, thread), &real)
        };
        let planned = worktree_sweep::plan(&repo, owners, SystemTime::now());
        let mut counts = BTreeMap::<String, usize>::new();
        let mut freed = 0;
        for planned in &planned {
            let owner = if planned.owners.is_empty() { "no thread" } else { "thread" };
            let states: Vec<_> = planned.owners.iter().map(|owner| format!("{:?}", owner.state)).collect();
            let label = match &planned.verdict {
                Verdict::Remove { rule, .. } => {
                    // The disk the real worktree takes now, read only.
                    freed +=
                        ar_repo::worktree::disk_use(&real.join(planned.worktree.folder.strip_prefix(&repo).unwrap()));
                    let landed = ar_repo::worktree::check(&planned.worktree.folder, ar_repo::worktree::Rule::Landed);
                    let landed = if landed == ar_repo::worktree::Check::Removable { "landed" } else { "settled only" };
                    format!("remove ({owner}, {rule:?}, {landed})")
                }
                Verdict::Keep(Reason::Kept(kept)) => format!("keep ({owner}): {}", kept.describe()),
                Verdict::Keep(reason) => format!("keep ({owner} {}): {reason:?}", states.join(",")),
            };
            println!("{label}\t{}", planned.worktree.folder.display());
            *counts.entry(label).or_default() += 1;
        }
        println!("{} worktrees; removing frees {} MB", planned.len(), freed / 1_000_000);
        for (label, count) in counts {
            println!("{count}\t{label}");
        }
        assert!(planned.iter().all(|planned| planned.worktree.folder.exists()), "a plan removes nothing");
    }
}
