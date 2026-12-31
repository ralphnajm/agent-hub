//! A thread at work, whether or not anyone is looking at it: its agent's
//! session, the conversation, the messages on their way to the agent, and
//! the rules the session answers permission requests with.
//!
//! The chat view shows a runner; tasks start runners nobody has open. All
//! that reaches the agent goes through the runner's [`Delivery`]: the
//! user's messages, task messages, comments and review answers, each as soon
//! as the agent can take it in, the waiting ones saved with the thread. The
//! runner reports where its thread stands as [`ThreadEvent`]s, which keep its
//! task in step.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, Task, WeakEntity};

use crate::agents;
use crate::clock::{now, now_millis};
use crate::pull_requests::PullRequests;
use crate::ui::files::Folder;
use crate::ui::workspace::Catalog;
use ar_agents::decision::{Decision, Reply};
use ar_agents::delivery::{
    Addressee, BotNotice, Delivery, MessageCard, NoticeBatch, NoticeKind, Origin, PauseNotice, Queued, Steering, Step,
    WorkerRequest,
};
use ar_agents::handoff::{Continuation, HANDOFF_CAP, continuation_prompt};
use ar_agents::policy::ToolPolicy;
use ar_agents::title::TitleRequest;
use ar_agents::transcript::{
    Activity, Continued, Item, PreviousSession, Rewind, ToolStatus, Transcript, TurnEnding, cut_off_addressee,
};
use ar_agents::usage::{UsageUpdate, UsedUp};
use ar_agents::{
    AgentKind, AppToolCall, Attachment, BotSession, DetectedAgent, Event, Image, ModelOption, PassingError,
    PermissionMode, PlanStep, PromptAnswer, Provider, Session, StartOptions, ToolContent,
};
use ar_data::Entity as _;
use ar_data::app_usage::{Answerer, Count};
use ar_pi::account::Account as _;
use ar_repo::worktree::{Kept, Landed, Removal};
use ar_store::bots::{
    BotStore, COMPACT_REQUEST, HANDOFF_REQUEST, ROLLOVER_TOKENS, answered_note, bot_prompt, compacted_prompt,
    handoff_prompt, needs_rollover, unread_reply_note,
};
use ar_store::git_data::{self, GitAction, How, RemovalStatus, WorktreeRemoval};
use ar_store::mcp::McpAction;
use ar_store::policy::PolicyStore;
use ar_store::processes::{self, Process, ProcessAction};
use ar_store::thread_data::{self, StoredEntry, ThreadAction, TranscriptAction};
use ar_store::threads::{
    Draft, FirstStart, OpenQuestions, Participant, Participants, Pause, PausedBy, Retry, ThreadMeta, ThreadState,
    ThreadStore, TitleSource, title_from, worktree_name,
};
use ar_tasks::AgentSpec;
use ar_tasks::sync::ThreadEvent;
use ar_tools::gateway::{Caller, Follow, Owner};
use ar_tools::processes as process_tools;
use ar_tools::tasks::ToolRole;
use ar_tools::{ask_user, ipc, mcp};

use crate::app_usage::Wait;
use crate::usage::UsageBook;

mod commands;
mod elsewhere;
mod starting;
use commands::Commands;
pub use elsewhere::automation_number;
pub use starting::SdkState;
use starting::{First, SdkWait};

/// Paused runners share one pace for automatic recovery, across repos and agents.
#[derive(Default)]
struct LimitResumes {
    paused: Vec<WeakEntity<ThreadRunner>>,
    next: Option<Instant>,
}

impl Global for LimitResumes {}

impl LimitResumes {
    fn resume_next(cx: &mut App) {
        let clock = cx.background_executor().now();
        let resumes = cx.default_global::<Self>();
        if resumes.next.is_some_and(|next| clock < next) {
            return;
        }
        resumes.paused.retain(|runner| runner.upgrade().is_some());
        let now = now();
        let oldest = resumes
            .paused
            .clone()
            .into_iter()
            .filter_map(|runner| {
                let runner = runner.upgrade()?;
                let thread = runner.read(cx);
                let pause = thread.pause.as_ref()?;
                (thread.auto_resumes < MAX_AUTO_RESUMES
                    && thread.ready_after_limit(pause, now, cx)
                    && thread.has_limit_work(pause))
                .then_some((pause.since, runner))
            })
            .min_by_key(|(since, _)| *since);
        if let Some((_, runner)) = oldest {
            cx.default_global::<Self>().next = Some(clock + LIMIT_RESUME_SPACING);
            runner.update(cx, |runner, cx| {
                runner.auto_resumes += 1;
                runner.resume_after_limit(false, cx);
            });
            cx.spawn(async |cx| {
                cx.background_executor().timer(LIMIT_RESUME_SPACING).await;
                cx.update(Self::resume_next);
            })
            .detach();
        }
    }
}

/// What every thread shares: the agents, their models, where the app
/// listens for the tool server it gives them, and where threads and the
/// repos' rules are kept.
#[derive(Clone)]
pub struct SharedContext {
    pub agents: Vec<DetectedAgent>,
    pub catalog: Entity<Catalog>,
    pub app_socket: Option<PathBuf>,
    /// Where the app takes the same requests from within itself.
    pub app_requests: Option<async_channel::Sender<ipc::Incoming>>,
    pub store: ThreadStore,
    pub policies: PolicyStore,
    pub reviews: Entity<PullRequests>,
}

/// A thread to run: a new one, or one from an earlier run.
pub struct ThreadInit {
    pub id: String,
    pub meta: Option<ThreadMeta>,
    /// The newest items of its conversation, from place `offset` on.
    pub items: Vec<Item>,
    pub offset: usize,
    /// The bot whose thread it is: known from the start, since what waits
    /// for the thread's agent may start its session at once.
    pub bot: Option<BotLink>,
    /// Whether it's a ticket's planner: known from the start, like `bot`.
    pub planner: bool,
}

impl ThreadInit {
    /// A thread that hasn't started.
    pub fn new(id: String) -> Self {
        Self { id, meta: None, items: Vec::new(), offset: 0, bot: None, planner: false }
    }
}

/// How many of a thread's newest items it opens with, and how many more each
/// scroll to the top brings: a window comfortably past what the chat shows.
pub const TRANSCRIPT_PAGE: usize = 200;

/// The thread changed in a way worth saving: a message was sent, the agent
/// gave its session id, or a turn ended.
#[derive(Debug, Clone, Copy)]
pub struct SaveThread;

/// The agent moved to another folder, such as a worktree; `None` for the repo's.
#[derive(Debug, Clone)]
pub struct MoveWorkspace(pub Option<PathBuf>);

/// Earlier items came in front of the conversation's, this many: the chat
/// keeps its place.
#[derive(Debug, Clone, Copy)]
pub struct ItemsPrepended(pub usize);

/// The conversation changed from this item on (an item past the end means
/// only what the agent is doing changed).
#[derive(Debug, Clone, Copy)]
pub struct ItemsChanged(pub usize);

/// The thread's agent isn't offered any more and there's work for it: the
/// workspace carries it on with who takes over ([`ThreadRunner::successor`]).
#[derive(Debug, Clone, Copy)]
pub struct PassOn;

impl EventEmitter<PassOn> for ThreadRunner {}
impl EventEmitter<SaveThread> for ThreadRunner {}
impl EventEmitter<MoveWorkspace> for ThreadRunner {}
impl EventEmitter<ItemsChanged> for ThreadRunner {}
impl EventEmitter<ItemsPrepended> for ThreadRunner {}
impl EventEmitter<ThreadEvent> for ThreadRunner {}

/// One thread: a conversation with one agent, in one repo.
pub struct ThreadRunner {
    id: String,
    created: i64,
    /// When the user last wrote in it or a turn of it last ended ([`ThreadMeta::moved`]).
    moved: i64,
    pub agents: Vec<DetectedAgent>,
    /// The agent of the thread, among `agents`; fixed once it has started.
    active: usize,
    /// Whether an agent, model or effort was picked for the thread: one not
    /// started without a pick starts on the default model.
    picked: bool,
    /// The model and effort picked for the thread, passed on when its session starts.
    model_choice: Option<String>,
    effort_choice: Option<String>,
    /// What a thread of an agent from before goes on with once Agent Hub's own takes over, as its
    /// ticket was run ([`Self::run_on`]); its own model or the nearest without it.
    runs_next: Option<AgentSpec>,
    /// The permission mode the running session works in, as started, switched
    /// or as the agent said: brought in line with the app's before each message.
    session_mode: Option<PermissionMode>,
    pub catalog: Entity<Catalog>,
    /// The reviews agents asked for, the thread's among them.
    pub reviews: Entity<PullRequests>,
    app_socket: Option<PathBuf>,
    app_requests: Option<async_channel::Sender<ipc::Incoming>>,
    /// The tools of the thread's session: a bot's, its worker's or an agent's.
    tool_role: ToolRole,
    /// The calls of the app's tools the session waits on, by their ids.
    app_calls: HashMap<String, CallGuard>,
    /// The commands a bot's turn runs, which the app may have go on without it.
    commands: Commands,
    /// The server and tool each tool of the user's MCP servers is, by the
    /// name the app's own agent was given it under.
    server_tools: HashMap<String, (String, String)>,
    store: ThreadStore,
    policies: PolicyStore,
    /// The rules the repo's sessions answer permission requests with.
    policy: ToolPolicy,
    /// The repo folder.
    cwd: PathBuf,
    /// The folder the thread works in.
    folder: Entity<Folder>,
    /// Whether the user asked to stop the turn, which then ends as stopped.
    stopping: bool,
    /// What the stopped turn's line says when someone other than the user
    /// stopped it, such as "Stopped by Hubie: pausing all work".
    stop_note: Option<String>,
    /// Whether the thread is marked done; a new message reopens it.
    finished_at: Option<i64>,
    /// Whether the thread's first session starts in a new git worktree, which its agent makes.
    pub in_worktree: bool,
    /// The folder the agent's session was started in, when it isn't the
    /// repo's: the session of an agent that carries the thread on starts
    /// in the folder the thread works in, and is resumed there.
    session_folder: Option<PathBuf>,
    /// The folder of its own the thread was last saved in, which may be gone.
    saved_folder: Option<PathBuf>,
    /// The first item changed since the thread was last saved.
    unsaved_from: Option<usize>,
    /// The entries the agent added to its own conversation since then.
    unsaved_entries: Vec<StoredEntry>,
    /// What was sent to an agent whose conversation the app stores and never
    /// got into it, for the next message to bring along.
    unheard: Unheard,
    session: Option<Session>,
    /// Open until the session before, which ends in the background, has ended.
    ending: Option<async_channel::Receiver<()>>,
    /// Set while Claude Code can't start without what's downloaded for it.
    sdk: Option<SdkWait>,
    /// Where the session just started goes back to, and when it started, until its first message.
    just_started: Option<(Option<String>, std::time::SystemTime)>,
    /// That message, until the agent of a session over ACP has it.
    first: Option<First>,
    pub transcript: Transcript,
    delivery: Delivery,
    /// The user's last message sent in this run of the app, with its files, to retry it.
    last_sent: Option<Queued>,
    /// Where the next session resumes the conversation up to, after messages were taken back.
    resume_at: Option<String>,
    events_task: Option<Task<()>>,
    /// Someone asked for what's being sent now, such as with Resume: it goes
    /// on with another agent in the thread's place whatever the permission mode.
    asked: bool,
    /// Which of its sessions the thread listens to, counting them: a session
    /// it stopped listening to isn't heard again, even for what it had
    /// already said (its exit, when the thread ended it).
    listening: u64,
    routing_turn: Option<ar_tasks::routing_history::Turn>,
    work_usage: ar_agents::WorkUsage,
    /// The models the agent said the turn ran on, for the task it works on.
    models_used: Vec<String>,
    /// Whether the worktree of a done thread can be removed, once checked.
    worktree_removal: Option<Removal>,
    /// Follows the folder's reads for the removal check, while the thread is done.
    folder_watch: Option<gpui::Subscription>,
    /// The last removal of its worktree asked for, by the user or the app:
    /// what the git connector says of it.
    removal: Entity<crate::data::Live<Option<WorktreeRemoval>>>,
    /// What the record said when last followed, to act on its changes once.
    removal_record: Option<WorktreeRemoval>,
    /// Whether the user asked for that removal in this run of the app: a
    /// failure shows in the conversation.
    removal_asked: bool,
    /// The bot whose thread this is, if it's one's.
    pub bot: Option<BotLink>,
    /// A ticket's planner: it reads the code and doesn't change it.
    pub planner: bool,
    /// Whether the session was started fresh, rather than resumed.
    fresh_session: bool,
    /// A bot's handoff to its next session, while it writes it: out of the conversation.
    handoff: Option<Handoff>,
    /// Holds delivery between bot turns until the context report arrives or times out.
    rollover_check: Option<Task<()>>,
    /// No handoff starts until another message of the conversation has gone to
    /// the agent: the last one was stopped or refused by the agent's usage
    /// limit, or the session is the fresh one it led to.
    handoff_put_off: bool,
    /// Times the user's wait for the agent's first words.
    wait: Wait,
    /// The user wrote and no finished turn has settled it yet.
    answer_owed: bool,
    /// The last finished turn was a bot or review turn with nothing to read.
    quiet_end: bool,
    /// What the turn that finished last came to.
    turn_ending: TurnEnding,
    /// Whom the running turn answers, when that isn't the chat.
    answering: Option<Addressee>,
    /// Whom the turn answered that left work running which the agent goes on with by itself.
    background_for: Option<Addressee>,
    /// The automation whose turn a message of the user's took to the chat before it was reported.
    unreported: Option<Addressee>,
    /// Visible comments by this agent when its quiet review turn began.
    review_comment_baseline: Option<usize>,
    /// Set by the agent saying its usage limit refused the running turn.
    limit_hit: Option<LimitHit>,
    /// What the agent said about its usage as its limit last refused a turn,
    /// which the app's usage book may not have taken in yet as the pause comes.
    limit_usage: Option<UsageUpdate>,
    /// How much work the agent started goes on outside its turn, as it last
    /// said: it takes up its work again by itself when that ends.
    background_work: usize,
    /// Whether a command the app runs in the background for the thread is
    /// waited on ([`processes::awaited`]). Unlike `background_work` it
    /// outlives the session, and is told of by itself after a restart.
    awaits_command: bool,
    /// The user, or someone for them, stopped the last turn that ended.
    turn_stopped: bool,
    /// How many times in a row the thread went on by itself after a usage
    /// limit and was refused again; it waits longer each time, and stops at
    /// [`MAX_AUTO_RESUMES`] for the user.
    auto_resumes: u32,
    /// Set while the agent's usage limit holds the thread; it goes on when the limit resets.
    pause: Option<Pause>,
    /// Set while the app waits to try again a turn that failed on a passing
    /// error (no network, or the agent's sign-in being renewed by another process).
    retry: Option<Retry>,
    /// The passing error the agent says its turn is about to finish with.
    passing: Option<PassingError>,
    /// What the turns counted in `retry_attempts` failed on.
    retry_why: PassingError,
    /// How many times in a row the thread's turn was tried again; the next
    /// is `retry_attempts + 1`, up to [`RETRY_ATTEMPTS`] unless it waits for the network.
    retry_attempts: u32,
    /// Whether the conversation shows the error that is being retried: it
    /// shows once, until a turn goes through or the retries are used up.
    retry_shown: bool,
    /// Wakes a waiting retry every [`LIMIT_TICK`] at most to look at the wall clock.
    retry_timer: Option<Task<()>>,
    /// What waits for the sign-in gate ([`crate::sign_in`]) before it goes to the agent: the
    /// steps of a start or turn, in order.
    gated_steps: Vec<Step>,
    /// The gate that let through what hasn't reached the API yet.
    awaiting_api: Option<AgentKind>,
    /// Whose plan the running turn, or the last one, is on: what it says of
    /// usage is that plan's, whatever model is picked for the next meanwhile.
    running_plan: Option<Provider>,
    /// Adds the reset note to the bot's batch or the first message released.
    limit_reset_note: bool,
    /// Whether the conversation shows the error of the usage limit that holds
    /// the thread, or held it until it went on and was refused again: it
    /// shows once, until a turn goes through.
    limit_shown: bool,
    /// Wakes a paused thread every [`LIMIT_TICK`] at most to look at the wall
    /// clock: one long timer would run late after the machine slept.
    resume_timer: Option<Task<()>>,
    pause_notices: Vec<PauseNotice>,
    notice_timer: Option<Task<()>>,
    saved_notices: Option<NoticeBatch>,
    /// Follows the agent's usage while the thread is paused: a fresh read
    /// saying the limit is gone lets it go on at once.
    usage_watch: Option<gpui::Subscription>,
    /// When a paused thread may go on by itself at the earliest, in Unix
    /// seconds: later each time going on by itself was refused again.
    resume_after: i64,
    /// When a paused thread next has its agent's usage read again, in Unix seconds.
    next_usage_read: i64,
    /// Saves what the agent is writing once [`STREAM_SAVE`] has passed since it started
    /// changing; any other save takes its place.
    stream_save: Option<Task<()>>,
    /// Whether its last turn was cut short by the agent or the app ending, such as
    /// the app quitting mid-turn, until something is sent again.
    interrupted: bool,
    /// The continuation to send when the startup scheduler reaches this thread.
    restart_message: Option<String>,
    /// Its name as saved, for when its first message isn't at hand.
    title: Option<String>,
    /// Who named it: until something does, its first message does.
    title_source: TitleSource,
    /// The request for its name is out.
    naming: bool,
    /// The waiting messages and whether they were held, as last saved.
    saved_queue: (Vec<Queued>, bool),
    /// Who its agent works with: who started it, and the operator once they write in it or answer it.
    participants: Participants,
    task_party: Option<Participant>,
    /// The key of the ticket the thread is for.
    ticket: Option<String>,
    /// The requests its agent waits on that went to its bot, by id; the others
    /// wait until the bot can take them. Empty in the operator's threads.
    routed: HashSet<String>,
}

/// What names a chat from its first turn: its one message and the agent's
/// reply to it, from the conversation's `items` (the whole of it, from item
/// `offset` 0); none when the conversation holds more than the first turn,
/// or no reply yet.
fn first_turn_title_request(items: &[Item], offset: usize) -> Option<TitleRequest> {
    if offset != 0 {
        return None;
    }
    let mut users = items.iter().filter(|item| matches!(item, Item::User { .. }));
    let (Some(Item::User { text, .. }), None) = (users.next(), users.next()) else { return None };
    let reply: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            Item::Agent { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    if text.trim().is_empty() || reply.is_empty() {
        return None;
    }
    Some(TitleRequest { user: text.clone(), reply: reply.join("\n\n") })
}

/// What a thread was before it went on with another agent, to go back to if that agent can't start.
struct Handing {
    pause: Option<Pause>,
    active: usize,
    model_choice: Option<String>,
    effort_choice: Option<String>,
    in_worktree: bool,
    session_folder: Option<PathBuf>,
    interrupted: bool,
    restart_message: Option<String>,
    limit_shown: bool,
    auto_resumes: u32,
    /// The questions held for the user's answer, by their places.
    held: Vec<(usize, Item)>,
    /// The session's id, checkpoint, model and effort, as the transcript had them.
    session: (Option<String>, Option<String>, Option<String>, Option<String>),
}

/// What came of asking a thread to go on past a usage limit's pause ([`ThreadRunner::go_on_if_free`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoOn {
    /// No usage limit held it.
    NotPaused,
    /// The limit was gone: it went on.
    WentOn,
    /// The agent's usage says it's still limited: until then, if known.
    Limited { until: Option<i64> },
    /// Someone paused it ([`Pause::label`] says who), until it's resumed or `until`.
    Held { label: String, until: Option<i64> },
    /// What was sent to it waits, for this reason ([`ThreadRunner::why_held`]).
    Waits(String),
}

impl GoOn {
    /// What a tool that asked the thread to go on tells its caller, if anything.
    pub fn answer(self, now: i64) -> Option<String> {
        match self {
            Self::Held { label, until } => Some(format!(
                "It's paused ({label}){}: it and what's sent to it wait until it's resumed (task_resume, or Resume in \
                 the thread).",
                until.map_or_default(|until| format!(
                    " until {} local time (in {})",
                    crate::usage::clock_time(until, now),
                    crate::usage::span(until - now)
                )),
            )),
            Self::NotPaused => None,
            Self::Waits(why) => Some(why),
            Self::WentOn => Some("Its agent's usage limit had paused it; the limit is gone, so it went on.".into()),
            Self::Limited { until: Some(until) } => Some(format!(
                "It's paused by its agent's usage limit, which resets at {} local time (in {}); it goes on by itself then.",
                crate::usage::clock_time(until, now),
                crate::usage::span(until - now),
            )),
            Self::Limited { until: None } => Some(
                "It's paused by its agent's usage limit; it goes on by itself once the agent's usage says the limit is gone."
                    .into(),
            ),
        }
    }
}

/// Who a thread goes on with, in place of its agent: another agent, or the
/// same one with another model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinueWith {
    pub agent: AgentKind,
    /// One of the agent's models, by id or name; its default when `None`.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Why, when whoever asks says; by default what stopped the thread.
    pub reason: Option<String>,
}

/// The usage limit that refused a turn, as the agent said: when it resets, if it did.
#[derive(Debug, Clone, Copy)]
struct LimitHit {
    until: Option<i64>,
}

/// A bot handing over to its next session: the turn of the session that
/// ends in which it brings its memory up to date and writes the next one's
/// first message. The thread shows as working, and none of the turn joins
/// its conversation.
struct Handoff {
    /// What the bot does in that turn; its last reply is the handoff.
    turn: Transcript,
    /// The user stopped it: the session stays.
    stopped: bool,
}

/// The context, in tokens, past which a bot on Agent Hub's own agent hands
/// over. A debug build takes it from `AGENT_HUB_HANDOFF_AT`, for checks and
/// trials that can't fill a context.
fn handoff_at() -> u64 {
    #[cfg(debug_assertions)]
    if let Some(at) = std::env::var("AGENT_HUB_HANDOFF_AT").ok().and_then(|at| at.parse().ok()) {
        return at;
    }
    ROLLOVER_TOKENS
}

/// A bot's thread: its sessions start with the bot's instructions and
/// memory, and get the bot's tools.
#[derive(Debug, Clone)]
pub struct BotLink {
    pub store: BotStore,
    pub id: String,
}

impl BotLink {
    /// What the bot's next session starts with: who it is, its instructions and its memory,
    /// and its last handoff unless the session has it as its first message (`handed_over`).
    fn prompt(&self, handed_over: bool) -> Option<String> {
        let bot = self.store.get(&self.id)?;
        let (memory, cut) = self.store.memory_index(&self.id);
        let checkpoint = self.store.checkpoint(&self.id).filter(|_| !handed_over);
        Some(bot_prompt(
            &bot,
            &self.store.instructions(&self.id),
            &memory,
            cut,
            checkpoint.as_deref(),
            &self.store.home(&self.id),
        ))
    }

    /// Notes when the bot's session started, or that it has none.
    fn set_session_started(&self, started: Option<i64>) {
        if let Some(mut bot) = self.store.get(&self.id) {
            bot.session_started = started;
            if let Err(err) = self.store.save(&bot) {
                tracing::error!("Could not save the bot {}: {err}", self.id);
            }
        }
    }

    fn session_started(&self) -> Option<i64> {
        self.store.get(&self.id).and_then(|bot| bot.session_started)
    }

    /// The bot goes on with another model of its agent, in the session it has.
    fn set_model(&self, model: Option<String>, effort: Option<String>) {
        if let Some(mut bot) = self.store.get(&self.id) {
            (bot.model, bot.effort) = (model, effort);
            if let Err(err) = self.store.save(&bot) {
                tracing::error!("Could not save the bot {}: {err}", self.id);
            }
        }
    }

    /// The bot goes on with another agent: its record follows its thread.
    fn set_agent(&self, agent: AgentKind, model: Option<String>, effort: Option<String>) {
        if let Some(mut bot) = self.store.get(&self.id) {
            (bot.agent, bot.model, bot.effort, bot.session_started) = (agent, model, effort, None);
            if let Err(err) = self.store.save(&bot) {
                tracing::error!("Could not save the bot {}: {err}", self.id);
            }
        }
    }
}

/// Where what new threads run on is among `agents`.
fn new_position(agents: &[DetectedAgent]) -> Option<usize> {
    let kind = agents::for_new_work(agents);
    agents.iter().position(|agent| agent.kind == kind)
}

/// How a restored thread's first session starts: as its first message decided
/// when it was saved, a ticket's with no decision kept (saved before they were)
/// in a worktree where its agent can; any other as a new one.
fn restored_start(saved: Option<FirstStart>, first_ticket_message: bool, worktrees: bool) -> FirstStart {
    saved.filter(|_| first_ticket_message).unwrap_or(FirstStart { worktree: first_ticket_message && worktrees })
}

impl ThreadRunner {
    pub fn new(
        app: SharedContext,
        cwd: PathBuf,
        thread: ThreadInit,
        folder: Entity<Folder>,
        policy: ToolPolicy,
        cx: &mut Context<Self>,
    ) -> Self {
        let SharedContext { agents, catalog, app_socket, app_requests, store, policies, reviews } = app;
        let meta = thread.meta;
        // A thread keeps its own agent; a new one starts on the default. A bot's
        // gets its bot's (`choose`).
        let kind = meta.as_ref().map(|meta| meta.agent);
        let active = match kind {
            Some(kind) => agents.iter().position(|agent| agent.kind == kind),
            None => new_position(&agents),
        }
        .unwrap_or_default();
        // What a bot's worker asks goes to the bot, as the agent asks again; the operator's questions wait to be answered.
        let for_bot = meta.as_ref().is_some_and(|meta| meta.participants.works_for().is_some());
        let restart_message = meta
            .as_ref()
            .filter(|meta| meta.resume_on_start && meta.state == ThreadState::Interrupted && meta.paused.is_none())
            .map(|meta| {
                // What an agent whose conversation the app stores didn't get comes with the message anyway.
                let stored = agents::adapter(meta.agent).is_some_and(|adapter| adapter.context_format().is_some());
                restart_message(&thread.items, stored || meta.session_id.is_some(), !for_bot)
            });
        let holds = restart_message.is_some() && !for_bot;
        let mut transcript = Transcript::restore_holding(thread.offset, thread.items, holds);
        transcript.session_id = meta.as_ref().and_then(|meta| meta.session_id.clone());
        transcript.checkpoint = meta.as_ref().and_then(|meta| meta.checkpoint.clone());
        transcript.plan = meta.as_ref().map_or_default(|meta| meta.plan.clone());
        // Messages still waiting from before the app stopped go on now, unless a
        // usage limit, or a stopped or failed turn, holds them.
        let stored = crate::data::database().read(|read| thread_data::queue(read, &thread.id)).unwrap_or_else(|err| {
            tracing::error!("Could not read the thread's waiting messages: {err}");
            thread_data::StoredQueue::default()
        });
        let held = stored.held && (!stored.items.is_empty() || stored.notices.is_some());
        let saved_queue = (stored.items.clone(), held);
        let pending = stored.items;
        // A saved ticket whose first message is still queued starts with the ticket profile.
        let first_ticket_message = transcript.session_id.is_none()
            && transcript.offset == 0
            && transcript.items.is_empty()
            && pending.first().is_some_and(|message| message.origin == Origin::Task);
        let first_start = restored_start(
            meta.as_ref().and_then(|meta| meta.first_start),
            first_ticket_message,
            kind.and_then(agents::adapter).is_some_and(ar_agents::Adapter::worktrees),
        );
        let pause = meta
            .as_ref()
            .and_then(|meta| meta.paused.clone())
            .filter(|_| meta.as_ref().is_some_and(|meta| meta.state != ThreadState::Done));
        let successor = |kind| {
            if thread.bot.is_some() { agents::bots_successor(kind, &agents) } else { agents::successor(kind, &agents) }
        };
        let there = kind.is_some_and(|kind| agents.iter().any(|agent| agent.kind == kind && agents::offered(agent)));
        let resume = !pending.is_empty()
            && pause.is_none()
            && meta.as_ref().is_none_or(|meta| meta.retry.is_none())
            && !held
            && restart_message.is_none()
            // Or it goes on with another in its agent's place.
            && (there || kind.is_some_and(|kind| successor(kind).is_some()))
            && meta.as_ref().is_some_and(|meta| !matches!(meta.state, ThreadState::Done | ThreadState::Failed));
        let mut delivery = Delivery::restore(pending);
        delivery.set_pause_renderer(render_pause_notices);
        delivery.set_request_filter(worker_request_waits);
        let saved_notices = stored.notices;
        delivery.restore_notices(saved_notices.clone());
        // A chat with no repo has its sessions in a folder of its own.
        let session_folder = meta
            .as_ref()
            .and_then(|meta| meta.session_folder.clone())
            .or_else(|| ar_store::settings::is_no_repo(&cwd).then(|| ar_store::settings::no_repo_folder(&thread.id)));
        let removal = {
            let id = thread.id.clone();
            crate::data::Live::new(&[WorktreeRemoval::KIND], move |read| git_data::removal(read, &id), cx)
        };
        cx.observe(&removal, |this: &mut Self, _, cx| this.on_removal(cx)).detach();
        let mut this = Self {
            id: thread.id,
            created: meta.as_ref().map_or_else(now, |meta| meta.created),
            moved: meta.as_ref().map_or_else(now, |meta| meta.moved),
            agents,
            active,
            picked: meta.is_some(),
            model_choice: meta.as_ref().and_then(|meta| meta.model.clone()),
            effort_choice: meta.as_ref().and_then(|meta| meta.effort.clone()),
            runs_next: None,
            session_mode: None,
            catalog,
            reviews,
            app_socket,
            app_requests,
            tool_role: ToolRole::Agent,
            app_calls: HashMap::new(),
            commands: Commands::default(),
            server_tools: HashMap::new(),
            store,
            policies,
            policy,
            cwd,
            folder,
            stopping: false,
            stop_note: None,
            finished_at: meta.as_ref().filter(|meta| meta.state == ThreadState::Done).map(ThreadMeta::finished_at),
            in_worktree: first_start.worktree,
            session_folder,
            saved_folder: meta.as_ref().and_then(|meta| meta.workspace.clone()),
            unsaved_from: None,
            unsaved_entries: Vec::new(),
            unheard: Unheard::default(),
            session: None,
            ending: None,
            sdk: None,
            just_started: None,
            first: None,
            transcript,
            delivery,
            last_sent: None,
            resume_at: None,
            events_task: None,
            asked: false,
            listening: 0,
            routing_turn: None,
            work_usage: ar_agents::WorkUsage::default(),
            models_used: Vec::new(),
            worktree_removal: None,
            folder_watch: None,
            removal,
            removal_record: None,
            removal_asked: false,
            bot: thread.bot,
            planner: thread.planner,
            fresh_session: false,
            handoff: None,
            rollover_check: None,
            handoff_put_off: false,
            wait: Wait::default(),
            answer_owed: false,
            quiet_end: false,
            turn_ending: TurnEnding::default(),
            answering: None,
            background_for: None,
            unreported: None,
            review_comment_baseline: None,
            limit_hit: None,
            limit_usage: None,
            background_work: 0,
            awaits_command: false,
            turn_stopped: false,
            auto_resumes: 0,
            limit_shown: pause.as_ref().is_some_and(Pause::is_limit),
            pause,
            retry: meta.as_ref().and_then(|meta| meta.retry).filter(|_| there),
            passing: None,
            retry_why: meta.as_ref().and_then(|meta| meta.retry).map_or_default(|retry| retry.why),
            retry_attempts: meta
                .as_ref()
                .and_then(|meta| meta.retry)
                .map_or(0, |retry| retry.attempt.saturating_sub(1)),
            retry_shown: meta.as_ref().is_some_and(|meta| meta.retry.is_some()),
            retry_timer: None,
            gated_steps: Vec::new(),
            awaiting_api: None,
            running_plan: None,
            limit_reset_note: false,
            resume_timer: None,
            pause_notices: Vec::new(),
            notice_timer: None,
            saved_notices,
            usage_watch: None,
            resume_after: 0,
            next_usage_read: 0,
            stream_save: None,
            interrupted: meta.as_ref().is_some_and(|meta| meta.state == ThreadState::Interrupted),
            restart_message,
            saved_queue,
            title: meta.as_ref().map(|meta| meta.title.clone()),
            title_source: meta.as_ref().map_or_default(|meta| meta.title_source),
            naming: false,
            participants: meta.as_ref().map_or_default(|meta| meta.participants.clone()),
            task_party: None,
            ticket: None,
            routed: meta.and_then(|meta| meta.open_questions).map_or_default(|open| open.told.into_iter().collect()),
        };
        if held || this.restart_message.is_some() {
            let _ = this.delivery.stopped();
        }
        if this.is_done() {
            // Marked done while it wasn't loaded: nothing it asked waits.
            this.transcript.close_posted();
            this.check_worktree(cx);
        }
        if this.retry.is_some() {
            let _ = this.delivery.stopped();
            this.arm_retry(cx);
        }
        if this.pause.is_some() {
            let _ = this.delivery.stopped();
            // Its time may have come while the app was closed: the first tick goes on then.
            this.arm_pause(cx);
        }
        if resume {
            let steps = this.delivery.release();
            this.run(steps, cx);
        }
        this.arm_notice_timer(cx);
        this
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The repo folder the thread works in.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The message being written in the thread: its own once it has
    /// started (`started`), the repo's new thread's before.
    pub fn draft(&self, started: bool) -> Option<Draft> {
        let thread = started.then_some(self.id.as_str());
        crate::data::database().read(|read| thread_data::draft(read, &self.cwd, thread)).unwrap_or_else(|err| {
            tracing::error!("Could not read the thread's draft: {err}");
            None
        })
    }

    /// Saves the message being written, through a thread action; once the
    /// thread has started, the new thread's draft it began as is done with.
    pub fn save_draft(&self, started: bool, draft: &Draft) -> Result<(), ar_data::Error> {
        let thread = started.then(|| self.id.clone());
        let action = ThreadAction::SaveDraft { repo: self.cwd.clone(), thread, draft: draft.clone() };
        crate::data::database().apply(&ar_data::Actor::Operator, &action).map(drop)
    }

    /// The thread's private folder for notes, drafts and intermediate files.
    pub fn scratch(&self) -> PathBuf {
        self.store.scratch_dir(&self.cwd, &self.id)
    }

    /// Notes the ticket the thread is for, by its key.
    pub fn set_ticket(&mut self, ticket: Option<String>) {
        self.ticket = ticket;
    }

    /// The thread as an MCP server started for it may name it.
    fn owner(&self, cx: &App) -> Owner {
        let bot = self.bot.as_ref().and_then(|bot| bot.store.get(&bot.id)).map(|bot| bot.name);
        let name = bot.or_else(|| self.ticket.clone()).or_else(|| self.meta(cx).map(|meta| meta.title));
        Owner { name: name.unwrap_or_else(|| "Agent Hub".to_owned()), scratch: self.scratch() }
    }

    pub fn folder(&self) -> &Entity<Folder> {
        &self.folder
    }

    pub fn activity(&self) -> Option<Activity> {
        if self.handoff.is_some() {
            return Some(Activity::HandingOver);
        }
        self.transcript.activity()
    }

    pub fn active(&self) -> usize {
        self.active
    }

    /// Offers `agents` instead, while the thread hasn't started: its choice stays if it's still there.
    pub fn set_agents_if_new(&mut self, mut agents: Vec<DetectedAgent>, cx: &mut Context<Self>) {
        // A program found since takes the place of its stand-in, also in a thread that has started.
        for known in &mut self.agents {
            if known.is_missing()
                && let Some(found) = agents.iter().find(|agent| agent.kind == known.kind)
            {
                *known = found.clone();
                cx.notify();
            }
        }
        if !self.transcript.items.is_empty() || self.session.is_some() {
            // It keeps its own, and knows who can take over while that one isn't offered.
            self.know_agents(&agents);
            cx.notify();
            return;
        }
        let kind = self.agent_kind();
        // One picked whose program is still missing stays the thread's.
        let missing = self.agents.get(self.active).filter(|agent| self.picked && agent.is_missing());
        if let Some(missing) = missing
            && !agents.iter().any(|agent| agent.kind == missing.kind)
        {
            agents.push(missing.clone());
        }
        self.active = kind.and_then(|kind| agents.iter().position(|agent| agent.kind == kind)).unwrap_or_default();
        self.agents = agents;
        // Agent Hub's own agent may only have been found now.
        if !self.picked && self.bot.is_none() {
            self.active = new_position(&self.agents).unwrap_or(self.active);
        }
        cx.notify();
    }

    /// Follows the default model as it changes, while the thread hasn't started
    /// and nothing was picked for it.
    pub fn follow_default(&mut self, cx: &mut Context<Self>) {
        if !self.picked && self.bot.is_none() && self.transcript.items.is_empty() && self.session.is_none() {
            self.active = new_position(&self.agents).unwrap_or(self.active);
        }
        cx.notify();
    }

    /// The default model, for a thread that starts on it: one with no model
    /// picked, on Agent Hub's own agent or because nothing was picked at all.
    fn default_choice(&self, cx: &App) -> Option<String> {
        let kind = self.agent_kind()?;
        let takes_it = kind == AgentKind::Hub || !self.picked;
        takes_it.then(|| agents::default_of(kind, self.catalog.read(cx).models_of(kind))).flatten()
    }

    /// The model the thread runs on when none was picked for it: the default
    /// model as its first session starts, then the agent's own.
    fn unpicked_model(&self, cx: &App) -> Option<String> {
        let kind = self.agent_kind()?;
        let catalog = self.catalog.read(cx);
        if self.transcript.session_id.is_none()
            && let Some(model) = self.default_choice(cx)
        {
            return Some(model);
        }
        // Unpicked, it starts on the agent's default, else on the first it lists.
        let first = || catalog.models_of(kind).first().map(|model| model.id.clone());
        catalog.model.get(&kind).cloned().or_else(first)
    }

    /// Adds those of `agents` the thread doesn't know, such as one turned on
    /// after it started, which it can go on with.
    pub fn know_agents(&mut self, agents: &[DetectedAgent]) {
        for agent in agents {
            if !self.agents.iter().any(|known| known.kind == agent.kind) {
                self.agents.push(agent.clone());
            }
        }
    }

    pub fn agent_kind(&self) -> Option<AgentKind> {
        self.agents.get(self.active).map(|agent| agent.kind)
    }

    /// Whose usage limits hold the thread, by the model it runs on ([`AgentKind::plan`]).
    pub fn usage_plan(&self) -> Option<Provider> {
        let model = self.model_choice.clone().or_else(|| self.reported_model());
        self.agent_kind()?.plan(model.as_deref())
    }

    /// [`Self::usage_plan`] for a turn about to start, which the agent may not
    /// have named a model for yet: then the one it starts with.
    fn turn_plan(&self, cx: &App) -> Option<Provider> {
        let kind = self.agent_kind()?;
        let model = self.model_choice.clone().or_else(|| self.reported_model());
        kind.plan(model.or_else(|| self.unpicked_model(cx)).as_deref())
    }

    /// The adapter whose plan and sign-in the turn runs on: Claude Code's for
    /// Agent Hub's own agent on Claude, else the thread's agent's.
    fn plan_adapter(&self) -> Option<&'static dyn ar_agents::Adapter> {
        agents::adapter(agents::runs_on(self.agent_kind()?, self.running_plan))
    }

    /// Until when Agent Hub's own agent may start no turn on the plan this
    /// thread runs on, a request of its having been charged to usage credits.
    fn credit_hold(&self, cx: &App) -> Option<i64> {
        let plan = self.turn_plan(cx).filter(|_| self.agent_kind() == Some(AgentKind::Hub))?;
        UsageBook::global(cx)?.read(cx).held_until(plan)
    }

    /// The `ChatGPT` plan's used-up limit, as its last usage report shows:
    /// Agent Hub's own agent sends it nothing until it resets, as the account
    /// may spend credits by itself.
    fn gpt_used_up(&self, cx: &App) -> Option<UsedUp> {
        if self.agent_kind() != Some(AgentKind::Hub) {
            return None;
        }
        UsageBook::global(cx)?.read(cx).status(Provider::ChatGpt)?.used_up(now())
    }

    /// The model the agent reported, using its picker id when known.
    pub(crate) fn reported_model(&self) -> Option<String> {
        self.transcript.current_model().map(|model| model.id.clone()).or_else(|| self.transcript.model.clone())
    }

    pub fn is_done(&self) -> bool {
        self.finished_at.is_some()
    }

    /// Whether this is a bot's own thread with the user, where the replies
    /// the user hasn't answered replace each other.
    pub fn is_bot_home(&self) -> bool {
        self.bot.is_some()
    }

    /// The bot whose own chat this is.
    pub fn bot_id(&self) -> Option<&str> {
        self.bot.as_ref().map(|bot| bot.id.as_str())
    }

    pub fn has_session(&self) -> bool {
        self.session.is_some()
    }

    /// Whether the session's agent takes a message during a turn, instead
    /// of after it.
    pub fn steers(&self) -> bool {
        self.session.as_ref().is_some_and(|session| session.steering() != Steering::BetweenTurns)
    }

    /// Whether the last bot or review turn ended with nothing to read, so
    /// it's no news for the inbox.
    pub fn quiet_end(&self) -> bool {
        self.quiet_end
    }

    /// What the turn that finished last came to.
    pub fn turn_ending(&self) -> &TurnEnding {
        &self.turn_ending
    }

    /// Whether the agent is working on a turn.
    pub fn is_busy(&self) -> bool {
        self.transcript.busy
    }

    /// The thread as its repo's list shows it; `None` before its first message.
    pub fn meta(&self, cx: &App) -> Option<ThreadMeta> {
        // Its first message names it; when that isn't at hand, the name it has.
        let title = if self.transcript.offset == 0 && !self.title_source.is_named() {
            self.transcript
                .items
                .iter()
                .find_map(|item| match item {
                    Item::User { text, attachments, .. } => {
                        let first = if text.is_empty() { attachments.join(", ") } else { text.clone() };
                        Some(title_from(&first))
                    }
                    _ => None,
                })
                .or_else(|| self.title.clone())
                // A first message that is still queued.
                .or_else(|| {
                    let first = self.delivery.pending().find(|message| message.origin != Origin::Handoff)?;
                    Some(title_from(&first.text)).filter(|title| !title.is_empty())
                })?
        } else {
            self.title.clone()?
        };
        Some(ThreadMeta {
            id: self.id.clone(),
            agent: self.agent_kind()?,
            title,
            title_source: self.title_source,
            created: self.created,
            updated: now(),
            moved: self.moved,
            finished_at: self.finished_at,
            session_id: self.transcript.session_id.clone(),
            model: self.model_choice.clone(),
            effort: self.effort_choice.clone().or_else(|| self.transcript.effort.clone()),
            workspace: Some(self.folder.read(cx).path().to_path_buf()).filter(|folder| *folder != self.cwd),
            session_folder: self.session_folder.clone(),
            branch: self.folder.read(cx).info.branch.clone(),
            state: self.state(),
            resume_on_start: self.restart_message.is_some(),
            // Not stopped, paused or done: those stay as they are after a restart.
            background: self.background_work > 0
                && !(self.turn_stopped || self.stopping)
                && self.pause.is_none()
                && !self.is_done(),
            plan: self.transcript.plan.clone(),
            checkpoint: self.transcript.checkpoint.clone(),
            paused: self.pause.clone(),
            retry: self.retry,
            participants: self.participants.clone(),
            first_start: self.transcript.session_id.is_none().then_some(FirstStart { worktree: self.in_worktree }),
            open_questions: self.transcript.posted().next().map(|(first, _)| OpenQuestions {
                at: self.transcript.offset + first,
                told: self
                    .transcript
                    .posted()
                    .filter(|(_, request)| self.routed.contains(&request.id))
                    .map(|(_, request)| request.id.clone())
                    .collect(),
            }),
        })
    }

    /// Takes the name a rename gave the thread, kept in the data layer, as its own.
    pub fn set_title(&mut self, title: &str, source: TitleSource) {
        if source.rank() >= self.title_source.rank() {
            self.title = Some(title.to_owned());
            self.title_source = source;
        }
    }

    /// What its first turn made of the chat to ask its agent's CLI for a name
    /// with, when the chat is one the app names: a person's own, or a bot's
    /// with the person, and not a ticket's; with its first line still its
    /// name, and nothing but that turn in it. A chat is asked once: a later
    /// turn, or a restart, doesn't ask again for one that went unnamed.
    fn title_request(&self) -> Option<TitleRequest> {
        let operator = self.participants.is_empty() || self.participants.has_operator();
        if self.title_source.is_named() || self.naming || self.task_party.is_some() || !operator {
            return None;
        }
        first_turn_title_request(&self.transcript.items, self.transcript.offset)
    }

    /// After the chat's first turn, asks its agent's CLI for a short name in
    /// the background; the first line stays its name until one comes, and if
    /// none does.
    fn name_after_first_turn(&mut self, cx: &mut Context<Self>) {
        if self.naming_held(cx) {
            return;
        }
        let agent = self.agents.get(self.active).filter(|agent| !agent.is_missing()).cloned();
        let (Some(request), Some(agent)) = (self.title_request(), agent) else {
            return;
        };
        self.naming = true;
        let asked = cx.background_spawn(async move { agents::name_chat(&agent, &request) });
        cx.spawn(async move |this, cx| {
            let name = asked.await;
            let _ = this.update(cx, |this, cx| this.named(name, cx));
        })
        .detach();
    }

    /// Whether the plan that names the chats of Agent Hub's own agent is used
    /// up or held: the request would spend credits too. It's `ChatGPT`'s, or
    /// Claude's when only that is signed in.
    fn naming_held(&self, cx: &App) -> bool {
        if self.agent_kind() != Some(AgentKind::Hub) {
            return false;
        }
        let provider = if crate::chatgpt::ACCOUNT.signed_in() { Provider::ChatGpt } else { Provider::Claude };
        UsageBook::global(cx).is_some_and(|book| {
            let book = book.read(cx);
            book.held_until(provider).is_some()
                || book.status(provider).is_some_and(|status| status.used_up(now()).is_some())
        })
    }

    fn named(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.naming = false;
        let Some(name) = name else { return };
        let action = ThreadAction::Rename { id: self.id.clone(), title: name, source: TitleSource::Auto };
        match crate::data::database().apply(&ar_data::Actor::App, &action) {
            Ok(applied) if !applied.changes.changes.is_empty() => {
                let stored = crate::data::database().read(|read| read.get::<thread_data::StoredThread>(&self.id));
                if let Ok(Some(stored)) = stored {
                    self.set_title(&stored.meta.title, stored.meta.title_source);
                    cx.notify();
                }
            }
            Ok(_) => tracing::info!("The chat was named already; the automatic name isn't used"),
            // A chat that isn't saved yet has no record to name.
            Err(err) => tracing::info!("Could not name the chat: {err}"),
        }
    }

    /// Who the thread's agent works with.
    pub fn participants(&self) -> &Participants {
        &self.participants
    }

    /// The bot whose thread this is, which the operator only reads; none for
    /// the operator's own, a bot's own chat among them.
    pub fn works_for(&self) -> Option<&str> {
        ar_tasks::participants::bot_of(&self.participants, self.bot.is_some())
    }

    /// Makes the thread `who`'s, if it's nobody's yet, and saves that.
    pub fn begin(&mut self, who: Participant, cx: &mut Context<Self>) {
        if self.participants.begin(who) {
            cx.emit(SaveThread);
        }
    }

    /// Whether the operator may do `what` here: never in a bot's thread, which
    /// they only read. Its bot goes through [`Self::decide`] and the
    /// deliveries, which don't ask this.
    fn operators(&self, what: &str) -> bool {
        let bot = self.works_for();
        if let Some(bot) = bot {
            tracing::warn!(thread = %self.id, bot, "Refused to {what}: the thread is a bot's, not the operator's");
        }
        bot.is_none()
    }

    /// Whether the thread works a bot's ticket: it has no `pull_request_open`, and finishes with
    /// `task_complete` for the bot to open the review.
    fn works_for_bot(&self) -> bool {
        matches!(self.task_party, Some(Participant::Bot(_)))
    }

    /// Makes the thread its ticket's assignee's (`party`), and returns the
    /// requests the new one is to be asked. A bot's own chat stays the operator's.
    pub fn set_task_party(
        &mut self,
        party: Option<Participant>,
        cx: &mut Context<Self>,
    ) -> Vec<ar_agents::PermissionRequest> {
        self.task_party.clone_from(&party);
        let Some(party) = party else { return Vec::new() };
        if self.bot.is_some() || self.participants.starter() == Some(&party) {
            return Vec::new();
        }
        self.participants = Participants::started_by(party);
        self.routed.clear();
        // Questions held for the operator since a restart aren't theirs any
        // more: the agent goes on, and asks its bot again.
        if self.works_for().is_some() && self.transcript.holds_questions() {
            self.transcript.drop_held();
            self.resume_after_restart(cx);
        }
        cx.emit(SaveThread);
        cx.notify();
        self.transcript.requests().cloned().collect()
    }

    /// Where the thread stands.
    pub fn state(&self) -> ThreadState {
        if self.is_done() {
            return ThreadState::Done;
        }
        if self.transcript.busy {
            // A crash while the interrupt is on its way must honor Stop. A bot's handoff
            // isn't a turn of the conversation: cut short, there's nothing to go on with.
            let idle = self.stopping || self.handoff.is_some();
            return if idle { ThreadState::Idle } else { ThreadState::Running };
        }
        if self.retry.is_some() || self.sdk.is_some() {
            return ThreadState::Retrying;
        }
        // Its message is sent: it waits only for the sign-in to be renewed by another run.
        if !self.gated_steps.is_empty() {
            return ThreadState::Running;
        }
        if self.pause.is_some() {
            return ThreadState::Paused;
        }
        match self.transcript.items.last() {
            Some(Item::Error { .. }) => ThreadState::Failed,
            Some(Item::Tool(tool)) if tool.status == ToolStatus::Interrupted => ThreadState::Interrupted,
            _ if self.interrupted => ThreadState::Interrupted,
            _ => ThreadState::Idle,
        }
    }

    /// Follows whether a command the app runs for the thread is waited on.
    pub fn set_awaits_command(&mut self, awaits: bool, cx: &mut Context<Self>) {
        if self.awaits_command != awaits {
            self.awaits_command = awaits;
            cx.notify();
        }
    }

    /// Starts a command of Agent Hub's own agent in the background; what its call answers.
    fn run_in_background(&mut self, input: &serde_json::Value, cx: &mut Context<Self>) -> Result<String, String> {
        let asked: process_tools::Background =
            serde_json::from_value(input.clone()).map_err(|err| format!("Couldn't read the command: {err}"))?;
        let actor = match &self.bot {
            Some(bot) => ar_data::Actor::Bot { id: bot.id.clone() },
            None => ar_data::Actor::Agent { thread: self.id.clone() },
        };
        let action = ProcessAction::Background {
            thread: self.id.clone(),
            command: asked.command,
            folder: self.folder.read(cx).path().to_path_buf(),
            shell: asked.shell,
            answers: self.answering,
        };
        let hub = crate::data::database();
        let applied = hub.apply(&actor, &action).map_err(|err| err.to_string())?;
        self.set_awaits_command(true, cx);
        let made = applied.changes.changes.iter().find(|change| change.kind == Process::KIND);
        let process = made
            .and_then(|change| hub.read(|read| processes::get(read, &change.id)).ok().flatten())
            .ok_or("The command wasn't started")?;
        Ok(process_tools::in_background(&process))
    }

    /// Whether the thread would read as idle but work its agent started still
    /// runs in the background, which the agent takes up by itself when it ends.
    /// For display only: between turns the thread behaves as an idle one.
    /// Anything that waits on someone, and a stopped turn, come first.
    pub fn in_background(&self) -> bool {
        (self.background_work > 0 || self.awaits_command)
            && !self.transcript.busy
            && !self.turn_stopped
            && self.state() == ThreadState::Idle
            && !self.asks_operator()
            && self.transcript.requests().next().is_none()
    }

    /// Whether this thread can be archived as done.
    pub fn can_mark_done(&self) -> bool {
        self.bot.is_none() && !self.is_busy() && !self.is_done()
    }

    /// Marks the thread done, archiving it; a new message reopens it.
    pub fn mark_done(&mut self, cx: &mut Context<Self>) {
        if !self.can_mark_done() {
            return;
        }
        self.finished_at = Some(now());
        crate::mcp::close_thread(&self.id);
        self.forget_restart();
        self.close_questions(cx);
        self.end_pause(cx);
        cx.emit(SaveThread);
        cx.emit(ThreadEvent::MarkedDone);
        self.check_worktree(cx);
        cx.notify();
    }

    /// Reopens an archived thread without sending a message or starting its agent.
    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        if !self.operators("reopen it") {
            return;
        }
        if self.finished_at.take().is_some() {
            self.worktree_removal = None;
            self.folder_watch = None;
            cx.emit(SaveThread);
            cx.notify();
        }
    }

    /// Whether the done thread's worktree can go: its work committed, and
    /// merged or pushed, as the git connector last read its folder; read again now.
    fn check_worktree(&mut self, cx: &mut Context<Self>) {
        let folder = self.folder.clone();
        if folder.read(cx).path() == self.cwd {
            self.worktree_removal = None;
            return;
        }
        self.worktree_removal.clone_from(&folder.read(cx).removal);
        // The removal check follows the folder's reads.
        self.folder_watch = Some(cx.observe(&folder, |this, folder, cx| {
            if this.is_done() {
                this.worktree_removal.clone_from(&folder.read(cx).removal);
                cx.notify();
            }
        }));
        folder.update(cx, Folder::refresh);
    }

    /// Where the done thread's worktree's work landed, when it can be removed.
    pub fn removable_worktree(&self) -> Option<&Landed> {
        match &self.worktree_removal {
            Some(Removal::Safe(landed)) if self.is_done() && !self.removal_pending() => Some(landed),
            _ => None,
        }
    }

    /// Whether a removal of its worktree waits for the git connector.
    fn removal_pending(&self) -> bool {
        self.removal_record.as_ref().is_some_and(|removal| removal.status == RemovalStatus::Pending)
    }

    /// The done thread's worktree, kept because removing it would lose work, and why.
    pub fn kept_worktree(&self, cx: &App) -> Option<(PathBuf, Kept)> {
        let removal = self.removal.read(cx).get().as_ref()?;
        let RemovalStatus::Kept { kept } = removal.status else { return None };
        (self.is_done() && git_data::same_path(&removal.folder, self.folder.read(cx).path()))
            .then(|| (removal.folder.clone(), kept))
    }

    /// Removes the worktree the sidebar's menu found safe to, if the thread
    /// is still done and works in it.
    pub fn remove_checked_worktree(&mut self, folder: &Path, landed: Landed, cx: &mut Context<Self>) {
        if self.is_done() && self.folder.read(cx).path() == folder {
            self.worktree_removal = Some(Removal::Safe(landed));
            self.remove_worktree(cx);
        }
    }

    /// Removes the done thread's worktree, ending its session first: a git
    /// action whose effect the git connector carries out (checking again
    /// first). Once done the thread goes back to the repo's folder (its
    /// branch stays); a failure shows as an error.
    pub fn remove_worktree(&mut self, cx: &mut Context<Self>) {
        if self.removable_worktree().is_some() {
            self.ask_removal(How::Asked, cx);
        }
    }

    /// Removes the done thread's kept worktree all the same, as the user
    /// confirmed: what isn't committed in it is lost; its branch stays.
    pub fn force_remove_worktree(&mut self, cx: &mut Context<Self>) {
        if self.kept_worktree(cx).is_some() {
            self.ask_removal(How::Forced, cx);
        }
    }

    fn ask_removal(&mut self, how: How, cx: &mut Context<Self>) {
        self.end_idle_session();
        self.worktree_removal = None;
        let info = &self.folder.read(cx).info;
        let (folder, branch) = (info.folder.clone(), info.branch.clone());
        let action = GitAction::RemoveWorktree { thread: self.id.clone(), folder, branch, how };
        if let Err(err) = crate::data::database().apply(&ar_data::Actor::Operator, &action) {
            let changed = self.push_error(format!("Couldn't remove the worktree: {err}"));
            self.changed(changed, cx);
            return;
        }
        self.removal_asked = true;
        cx.notify();
    }

    /// Ends the thread's session, which waits for nothing, so its worktree can go.
    fn end_idle_session(&mut self) {
        if self.session.is_some() && !self.is_busy() {
            self.stop_listening();
            self.session = None;
            self.delivery.ended();
        }
    }

    /// Ends the session of a thread whose worktree goes: at once when it
    /// waits, and after its stopped turn when its ticket's done, so the agent
    /// lets go of the folder (a Claude Code session keeps it locked).
    fn end_session_for_removal(&mut self, cx: &mut Context<Self>) {
        if self.stopping && self.session.is_some() {
            self.end_session(cx);
        } else {
            self.end_idle_session();
        }
    }

    /// Follows what the git connector says of the removal of its worktree:
    /// asked, its session ends; done, the thread goes back to its repo's
    /// folder; failed, the user who asked hears why.
    fn on_removal(&mut self, cx: &mut Context<Self>) {
        let Some(removal) = self.removal.read(cx).get().clone() else {
            self.removal_record = None;
            return;
        };
        let here = git_data::same_path(&removal.folder, self.folder.read(cx).path());
        let changed = self.removal_record.as_ref() != Some(&removal);
        self.removal_record = Some(removal.clone());
        if !changed || !here {
            return;
        }
        match &removal.status {
            RemovalStatus::Pending => self.end_session_for_removal(cx),
            RemovalStatus::Done => {
                self.end_session_for_removal(cx);
                // Its servers ran in the folder that's gone.
                crate::mcp::close_thread(&self.id);
                cx.emit(MoveWorkspace(None));
                cx.emit(SaveThread);
            }
            RemovalStatus::Failed { message } => {
                if self.removal_asked && !removal.auto {
                    let changed = self.push_error(message.clone());
                    self.changed(changed, cx);
                }
                self.check_worktree(cx);
            }
            RemovalStatus::Kept { .. } => {}
        }
        if removal.status != RemovalStatus::Pending {
            self.removal_asked = false;
        }
        cx.notify();
    }

    /// Makes the thread's worktree again from its branch if the app removed
    /// it as the thread was done, now that its agent runs again: the folder
    /// it's back in, which the thread follows.
    fn restore_worktree(&mut self, cx: &mut Context<Self>) -> Option<PathBuf> {
        let removal = self.removal.read(cx).get().clone()?;
        if removal.status != RemovalStatus::Done || removal.folder.exists() {
            return None;
        }
        let branch = removal.branch.as_deref()?;
        let restored = ar_repo::worktree::restore(&self.cwd, &removal.folder, branch);
        let hub = crate::data::database();
        if let Err(err) = hub.apply(&ar_data::Actor::App, &GitAction::Restored { thread: self.id.clone() }) {
            tracing::error!("Could not record the worktree made again: {err}");
        }
        match restored {
            Ok(()) => {
                tracing::info!(thread = %self.id, folder = %removal.folder.display(), "Made the thread's worktree again");
                cx.emit(MoveWorkspace(Some(removal.folder.clone())));
                Some(removal.folder)
            }
            Err(err) => {
                tracing::warn!(thread = %self.id, "Could not make the thread's worktree again: {err:#}");
                None
            }
        }
    }

    /// Saves the items changed since the last save, and the entries the agent
    /// added to its own conversation, together. As its agent's connector:
    /// what the thread holds is what the agent said. What couldn't be saved
    /// is kept for the next save.
    pub fn save_conversation(&mut self) -> Result<(), ar_data::Error> {
        let Some(kind) = self.agent_kind() else { return Ok(()) };
        let offset = self.transcript.offset;
        let first = self.unsaved_from.unwrap_or(usize::MAX);
        let changed = self.transcript.items.iter().cloned().enumerate().skip(first);
        let items: Vec<_> = changed.map(|(index, item)| (offset + index, item)).collect();
        let entries = std::mem::take(&mut self.unsaved_entries);
        if items.is_empty() && entries.is_empty() {
            return Ok(());
        }
        let connector = ar_data::Actor::Connector { name: ar_data::usage::key(kind) };
        let write = TranscriptAction::Write { thread: self.id.clone(), items, entries };
        let saved = crate::data::database().apply(&connector, &write);
        match (&saved, write) {
            (Err(_), TranscriptAction::Write { entries, .. }) => self.unsaved_entries = entries,
            _ => self.unsaved_from = None,
        }
        saved.map(drop)
    }

    /// Takes the saved conversation back to before the item at `index`, and
    /// the agent's own with it where the app stores it.
    fn cut_saved(&mut self, index: usize, actor: &ar_data::Actor) {
        let from = self.transcript.offset + index;
        self.unsaved_entries.retain(|stored| stored.item < from);
        self.unsaved_from = self.unsaved_from.filter(|first| *first < index);
        let truncate = TranscriptAction::Truncate { thread: self.id.clone(), from };
        if let Err(err) = crate::data::database().apply(actor, &truncate) {
            tracing::error!("Could not save the thread: {err}");
        }
    }

    /// Takes back the saved items from `index` on, which the agent dropped
    /// itself: its own conversation stays as it is.
    fn drop_saved(&mut self, index: usize) {
        self.unsaved_from = self.unsaved_from.filter(|first| *first < index);
        let from = self.transcript.offset + index;
        let dropped = TranscriptAction::Drop { thread: self.id.clone(), from };
        if let Err(err) = crate::data::database().apply(&ar_data::Actor::App, &dropped) {
            tracing::error!("Could not save the thread: {err}");
        }
    }

    /// The format of the entries of its agent's own conversation, for an
    /// agent whose conversation the app stores.
    fn context_format(&self) -> Option<u32> {
        self.agent_kind().and_then(agents::adapter).and_then(ar_agents::Adapter::context_format)
    }

    /// Whether going on with `agent` keeps the agent's own conversation: the
    /// app stores it, and any of the agent's models takes it up as it is.
    pub fn keeps_conversation(&self, agent: AgentKind) -> bool {
        self.agent_kind() == Some(agent) && self.context_format().is_some()
    }

    /// The agent's own conversation as stored, in `format`, for its next
    /// session to go on from, everything it said until now included. Without
    /// one that can be gone on from, the session is a fresh one, told of the
    /// chat ([`Self::start_over`]).
    fn stored_context(&mut self, format: u32, cx: &mut Context<Self>) -> Result<Vec<String>, String> {
        self.save_conversation().map_err(|err| format!("The conversation couldn't be saved: {err}"))?;
        let (mut entries, mut heard) = (Vec::new(), None);
        if self.transcript.session_id.is_some() {
            let stored = crate::data::database().read(|read| thread_data::context(read, &self.id, format));
            match stored.map_err(|err| format!("The conversation couldn't be read: {err}"))? {
                Some(stored) => (entries, heard) = (stored.entries, stored.heard),
                None => drop(self.start_over("its stored conversation couldn't be read", cx)),
            }
        }
        // What came since is at hand, unless the last turn alone was longer than that.
        let since = heard.map_or(self.transcript.offset, |heard| heard + 1);
        if since < self.transcript.offset {
            self.load_earlier(self.transcript.offset - since, cx);
        }
        let since = since.saturating_sub(self.transcript.offset).min(self.transcript.items.len());
        self.unheard = Unheard::of(&self.transcript.items[since..]);
        Ok(entries.into_iter().map(|stored| stored.entry.json).collect())
    }

    /// Gives up the agent's own conversation, which can't be gone on from: the
    /// next session is a fresh one, told of the chat as an agent taking the
    /// thread over is, and the chat says so, and why (`reason`). Returns what it's told.
    fn start_over(&mut self, reason: &str, cx: &mut Context<Self>) -> String {
        let name = self.agent_kind().map_or("The agent", AgentKind::name).to_owned();
        tracing::warn!(thread = %self.id, reason, "The agent's conversation can't be used; starting over from the chat");
        self.load_all(cx);
        let mark = Continued {
            with: format!("a fresh {name} session"),
            from: name,
            reason: Some(reason.to_owned()),
            previous: None,
        };
        let handoff = self.handoff_for(&mark, None, cx);
        self.transcript.session_id = None;
        self.transcript.checkpoint = None;
        let at = self.transcript.items.len();
        self.transcript.items.push(Item::FreshSession {
            bot: String::new(),
            handoff: Some(handoff.clone()),
            at: Some(now()),
            continued: Some(mark),
        });
        self.changed(at, cx);
        cx.emit(SaveThread);
        handoff
    }

    /// What a new session that takes the thread over is told of it, from the
    /// whole conversation ([`Self::load_all`]).
    fn handoff_for(&self, mark: &Continued, task: Option<&str>, cx: &App) -> String {
        let state = {
            let folder = self.folder.read(cx);
            folder_state(&folder.info, &folder.changes)
        };
        self.handoff_with(mark, task, Some(&state), None)
    }

    /// [`Self::handoff_for`] for the folder `state` describes, or for one that
    /// replaces a folder that's gone (`moved`).
    fn handoff_with(&self, mark: &Continued, task: Option<&str>, state: Option<&str>, moved: Option<&str>) -> String {
        continuation_prompt(
            &Continuation {
                previous: &mark.from,
                reason: mark.reason.as_deref(),
                task,
                items: &self.transcript.items,
                earlier: self.transcript.offset,
                plan: &self.transcript.plan,
                folder: state,
                moved,
                // Hub's background commands are the app's, and outlive a session.
                background_ended: self.agent_kind() != Some(AgentKind::Hub),
                bot: self.bot.is_some(),
            },
            HANDOFF_CAP,
        )
    }

    /// Whether earlier items of the conversation aren't at hand yet.
    pub fn has_earlier(&self) -> bool {
        self.transcript.offset > 0
    }

    /// Brings up to `count` earlier items of the conversation to hand, in
    /// front of the others; how many came. The chat keeps its place
    /// ([`ItemsPrepended`]).
    pub fn load_earlier(&mut self, count: usize, cx: &mut Context<Self>) -> usize {
        let to = self.transcript.offset;
        if to == 0 {
            return 0;
        }
        let from = to.saturating_sub(count);
        let read = crate::data::database().read(|read| thread_data::transcript(read, &self.id, from..to));
        match read {
            Ok(earlier) => {
                let came = earlier.len();
                self.transcript.prepend(earlier);
                if let Some(unsaved) = &mut self.unsaved_from {
                    *unsaved += came;
                }
                cx.emit(ItemsPrepended(came));
                cx.notify();
                came
            }
            Err(err) => {
                tracing::error!("Could not read the thread's earlier messages: {err}");
                0
            }
        }
    }

    /// Brings the whole conversation to hand, such as to search or export it.
    pub fn load_all(&mut self, cx: &mut Context<Self>) {
        let offset = self.transcript.offset;
        self.load_earlier(offset, cx);
    }

    /// Sets the agent's plan, as it gave it through the app's tool.
    pub fn set_plan(&mut self, steps: Vec<PlanStep>, cx: &mut Context<Self>) {
        self.transcript.plan = steps;
        cx.emit(SaveThread);
        cx.notify();
    }

    /// Follows the thread to the workspace `folder`.
    pub fn set_folder(&mut self, folder: Entity<Folder>, cx: &mut Context<Self>) {
        self.folder = folder;
        if self.is_done() {
            self.check_worktree(cx);
        }
        cx.notify();
    }

    /// Moves the thread to `folder`, where its session says it works, if it's
    /// not there yet.
    fn follow_folder(&self, folder: &Path, cx: &mut Context<Self>) {
        let same =
            |a: &Path, b: &Path| a == b || a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b));
        if same(folder, self.folder.read(cx).path()) {
            return;
        }
        let repo = same(folder, &self.cwd);
        cx.emit(MoveWorkspace((!repo).then(|| folder.to_path_buf())));
    }

    /// The models the user can pick: the session's, or before it starts, the catalog's.
    pub fn models(&self, cx: &App) -> Vec<ModelOption> {
        if !self.transcript.models.is_empty() {
            return self.transcript.models.clone();
        }
        let kind = self.agent_kind();
        kind.and_then(|kind| self.catalog.read(cx).models.get(&kind).cloned()).unwrap_or_default()
    }

    /// The model the thread uses, or will use once it starts.
    pub fn current_model(&self, cx: &App) -> Option<ModelOption> {
        if self.session.is_some() && self.transcript.model.is_some() {
            return self.transcript.current_model().cloned();
        }
        let models = self.models(cx);
        if let Some(choice) = &self.model_choice {
            return models.into_iter().find(|option| &option.id == choice);
        }
        let default = self.unpicked_model(cx)?;
        models.into_iter().find(|option| option.model.as_deref() == Some(default.as_str()) || option.id == default)
    }

    /// The model that says what the thread runs on, for its mark: the one picked
    /// or reported, else what it starts on.
    pub fn face_model(&self, cx: &App) -> Option<String> {
        let model = self.model_choice.clone().or_else(|| self.reported_model());
        model.or_else(|| self.unpicked_model(cx).filter(|_| self.agent_kind() == Some(AgentKind::Hub)))
    }

    /// Has a thread not started run on `kind` with its model `id`.
    pub fn start_on(&mut self, kind: AgentKind, id: &str, cx: &mut Context<Self>) {
        if self.choose(kind, Some(id.to_owned()), None)
            && let Some(bot) = &self.bot
        {
            bot.set_agent(kind, Some(id.to_owned()), None);
        }
        // What waited for Claude Code goes to an agent that waits for nothing.
        if self.sdk.is_some() && self.agent_kind() != Some(AgentKind::Claude) {
            self.sdk = None;
            let steps = self.delivery.release();
            self.run(steps, cx);
        }
        cx.notify();
    }

    pub fn current_effort(&self, cx: &App) -> Option<String> {
        if self.session.is_some() && self.transcript.effort.is_some() {
            return self.transcript.effort.clone();
        }
        self.effort_choice
            .clone()
            .or_else(|| self.agent_kind().and_then(|kind| self.catalog.read(cx).effort.get(&kind).cloned()))
    }

    pub(crate) fn routing_agent(&self, cx: &App) -> Option<AgentSpec> {
        let kind = self.agent_kind()?;
        let model = self
            .current_model(cx)
            .map(|model| model.id)
            .or_else(|| self.reported_model())
            .or_else(|| self.model_choice.clone());
        Some(AgentSpec { kind, model, effort: self.current_effort(cx) })
    }

    pub(crate) fn begin_routing_turn(&mut self, moves_from_review: bool, cx: &mut Context<Self>) {
        if self.routing_turn.is_none()
            && self.transcript.busy
            && let Some(agent) = self.routing_agent(cx)
        {
            let thread = ar_tasks::ThreadRef { repo: self.cwd.clone(), id: self.id.clone() };
            let hub = crate::data::hub(cx);
            let reported = self.transcript.model.as_deref();
            match ar_tasks::routing_history::Turn::begin(&hub, &thread, &agent, reported, moves_from_review) {
                Ok(turn) => self.routing_turn = turn,
                Err(err) => tracing::error!(thread = %self.id, "Could not record the task's turn: {err}"),
            }
        }
    }

    fn finish_routing_turn(&mut self, paused: bool, cx: &mut Context<Self>) {
        let usage = std::mem::take(&mut self.work_usage);
        let models = std::mem::take(&mut self.models_used);
        if let Some(turn) = self.routing_turn.take()
            && let Err(err) = turn.finish(&crate::data::hub(cx), usage, paused, models)
        {
            tracing::error!(thread = %self.id, "Could not record the task's usage: {err}");
        }
    }

    /// Sends the user's message. It goes first: what waited for the agent
    /// (held after a failed or stopped turn) goes after it. False when the
    /// session couldn't start, so the message stays with the user.
    /// `files` go by their paths, which the agent reads itself; `images` (files
    /// kept with the thread) go along with the message. Refused in a bot's thread.
    pub fn send_user(
        &mut self,
        text: String,
        files: Vec<PathBuf>,
        images: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.operators("send the operator's message") {
            return false;
        }
        self.moved = now();
        self.begin(Participant::Operator, cx);
        // A new message reopens a thread marked done, and goes on past a pause.
        self.finished_at = None;
        self.end_pause(cx);
        let message = Queued {
            id: message_id(),
            text,
            attachments: files,
            images,
            origin: Origin::User,
            cards: Vec::new(),
            pauses: Vec::new(),
        };
        let steps = if self.sdk.is_some() {
            // It joins what waits already.
            self.retry_sdk(cx);
            self.delivery.deliver(message)
        } else {
            self.delivery.deliver_first(message)
        };
        self.wait.ask(Instant::now());
        let started = self.run(steps, cx);
        if started {
            self.close_questions(cx);
        } else {
            self.wait.forget();
        }
        started
    }

    /// Sends the user's message while a turn runs: at the earliest point the
    /// agent can take it in, joined with the user's message still waiting,
    /// if any. It goes at once when nothing runs.
    pub fn queue_user(&mut self, text: String, files: Vec<PathBuf>, images: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !self.operators("queue the operator's message") {
            return;
        }
        self.moved = now();
        self.begin(Participant::Operator, cx);
        self.finished_at = None;
        let message = Queued {
            id: message_id(),
            text,
            attachments: files,
            images,
            origin: Origin::User,
            cards: Vec::new(),
            pauses: Vec::new(),
        };
        let steps = self.delivery.deliver(message);
        self.run(steps, cx);
        self.close_questions(cx);
    }

    /// The messages waiting for the agent that can still be taken back, in
    /// the order they'll go: the user's joined into one.
    #[cfg(all(test, unix))]
    pub fn waiting(&self) -> Vec<Queued> {
        self.delivery.waiting()
    }

    /// The user's messages waiting for the agent, as the chat lists them.
    /// What the app delivers itself (task notices, other threads' messages)
    /// waits out of sight, and goes in when the agent can take it.
    pub fn queued(&self) -> Vec<Queued> {
        self.delivery.waiting().into_iter().filter(|message| message.origin.is_user()).collect()
    }

    /// Whether the waiting messages are held, after a failed or stopped turn,
    /// until the user resumes or sends a message.
    pub fn is_held(&self) -> bool {
        self.delivery.is_paused() && self.sdk.is_none()
    }

    /// Lets what waits go again after a stopped turn held it, as a new
    /// message from the user would: for a message from another thread, which
    /// would otherwise wait for the user. A pause or a failed turn still holds it.
    pub fn release_stopped(&mut self, cx: &mut Context<Self>) {
        let stopped =
            matches!(self.transcript.items.last(), Some(Item::Notice { text }) if text.starts_with("Stopped"));
        if stopped && self.pause.is_none() && !self.transcript.busy && self.delivery.is_paused() {
            let steps = self.delivery.release();
            self.run(steps, cx);
        }
    }

    /// Lets what waits go once something new was sent to a thread whose turn
    /// failed: what comes from a thread, a bot or the app has it go on. One
    /// that someone stopped or paused, or that waits for its next try, still waits.
    fn release_failed(&mut self, cx: &mut Context<Self>) {
        if self.state() == ThreadState::Failed
            && !self.turn_stopped
            && self.restart_message.is_none()
            && self.delivery.is_paused()
        {
            let steps = self.delivery.release();
            self.run(steps, cx);
        }
    }

    /// Why what was just sent to the thread waits, for whoever sent it, when
    /// neither a pause nor a usage limit says so ([`Self::go_on_if_free`]).
    pub fn why_held(&self) -> Option<String> {
        if let Some(retry) = self.retry {
            return Some(format!(
                "Your message is held: the thread's last turn failed ({}). It tries again by itself, and gets your \
                 message then.",
                retry_text(&retry, now())
            ));
        }
        if self.sdk.is_some() {
            return Some(
                "Your message waits: Agent Hub is downloading what Claude Code needs to start. It goes by itself then."
                    .to_owned(),
            );
        }
        if !self.delivery.is_paused() {
            return None;
        }
        Some(match self.transcript.items.last() {
            Some(Item::Error { text, .. }) if !self.turn_stopped => {
                format!("Your message is held: the thread couldn't go on ({text}).")
            }
            _ if self.restart_message.is_some() => {
                "Your message is held: the app's restart cut the thread off, and it goes on with that first.".to_owned()
            }
            _ => "Your message is held: the thread was stopped, and gets it when it's resumed.".to_owned(),
        })
    }

    /// Takes back a waiting review answer.
    pub fn take_waiting(&mut self, id: &str, cx: &mut Context<Self>) -> Option<Queued> {
        let (message, steps) = self.delivery.take(id);
        self.forget_sdk_if_idle();
        self.run(steps, cx);
        message
    }

    /// Takes back the user's waiting message, joined into one, such as to
    /// edit it: it leaves the queue until it's sent again.
    pub fn take_user_waiting(&mut self, cx: &mut Context<Self>) -> Option<Queued> {
        let (message, steps) = self.delivery.take_user();
        self.forget_sdk_if_idle();
        self.run(steps, cx);
        message
    }

    /// Asks questions, as Claude Code would, for screenshots.
    #[cfg(debug_assertions)]
    pub fn test_prompts(&mut self, cx: &mut Context<Self>) {
        use ar_agents::{Choice, PermissionRequest, Prompt, Question, ToolKind, transcript::Tool};
        let choice = |label: &str, description: &str| Choice { label: label.into(), description: description.into() };
        let prompts = [Prompt::Questions {
            questions: vec![
                Question {
                    question: "Where should the settings move?".into(),
                    header: "Folder".into(),
                    options: vec![choice("~/.config/agent-hub", "The new name"), choice("Keep both", "")],
                    multiple: false,
                },
                Question {
                    question: "Which platforms should I test?".into(),
                    header: "Platforms".into(),
                    options: vec![choice("Linux", ""), choice("macOS", ""), choice("Windows", "")],
                    multiple: true,
                },
            ],
        }];
        for (number, prompt) in prompts.into_iter().enumerate() {
            let tool = "AskUserQuestion";
            let request = PermissionRequest {
                id: format!("test-{number}"),
                tool_call_id: None,
                tool: tool.into(),
                kind: ToolKind::Other,
                summary: String::new(),
                input: "{}".into(),
                always: None,
                prompt: Some(prompt),
            };
            self.transcript.items.push(Item::Tool(Box::new(Tool {
                id: format!("test-{number}"),
                name: tool.into(),
                kind: ToolKind::Other,
                summary: if number == 0 { "Where should the settings move?".into() } else { "The plan".into() },
                status: ToolStatus::Asking(request),
                output: None,
                label: String::new(),
                server: None,
                input: String::new(),
                subagent: None,
                asked: None,
            })));
        }
        let first = self.transcript.items.len() - 2;
        self.changed(first, cx);
    }

    /// Holds two messages, as a stopped turn would, for screenshots.
    #[cfg(debug_assertions)]
    pub fn test_hold(&mut self, cx: &mut Context<Self>) {
        let _ = self.delivery.stopped();
        for text in ["Then run the tests and fix what fails", "Also update the changelog"] {
            let message = Queued {
                id: message_id(),
                text: text.to_owned(),
                attachments: Vec::new(),
                images: Vec::new(),
                origin: Origin::User,
                cards: Vec::new(),
                pauses: Vec::new(),
            };
            self.delivery.deliver(message);
        }
        cx.notify();
    }

    /// Sends what waits again, after a failed or stopped turn held it; after
    /// a usage limit's pause, tells the agent to go on first; after someone's
    /// pause, resumes it.
    pub fn resume(&mut self, cx: &mut Context<Self>) {
        if self.pause.as_ref().is_some_and(|pause| !pause.is_limit()) {
            self.resume_pause(cx);
            return;
        }
        if self.pause.is_some() {
            self.auto_resumes = 0;
            self.resume_after_limit(true, cx);
            return;
        }
        if self.restart_message.is_some() {
            self.resume_cut_off(true, cx);
        } else {
            self.asked = true;
            let steps = self.delivery.release();
            self.run(steps, cx);
            self.asked = false;
        }
    }

    /// What holds the thread, while something does: its agent's usage limit, or someone's pause.
    pub fn pause(&self) -> Option<&Pause> {
        self.pause.as_ref()
    }

    /// What the agent said about its usage as its limit paused the thread,
    /// while the limit holds it.
    pub fn limit_usage(&self) -> Option<&UsageUpdate> {
        self.limit_usage.as_ref().filter(|_| self.pause.as_ref().is_some_and(Pause::is_limit))
    }

    /// Holds the thread until its agent's usage limit resets: at `until`, or
    /// when the agent's usage says it has. Someone's pause stays as it is.
    fn pause_for_limit(&mut self, until: Option<i64>, interrupted: bool, cx: &mut Context<Self>) {
        if self.pause.as_ref().is_some_and(|pause| !pause.is_limit()) {
            let steps = self.delivery.stopped();
            self.run(steps, cx);
            return;
        }
        let until = until.or_else(|| {
            let (book, plan) = (UsageBook::global(cx)?, self.running_plan?);
            book.read(cx).status(plan)?.limited_until(now())
        });
        // A reset time already past says nothing: the agent's usage is read again instead.
        let until = until.filter(|until| *until > now());
        self.pause = Some(Pause::limit(now(), until, interrupted));
        // Waiting for a limit isn't waiting for the agent.
        self.wait.forget();
        tracing::info!(thread = %self.id, ?until, "Paused by the agent's usage limit");
        let steps = self.delivery.stopped();
        self.run(steps, cx);
        self.arm_pause(cx);
        cx.emit(SaveThread);
        cx.notify();
    }

    /// Keeps a turn from starting until `until`, and pauses the thread until then.
    fn hold_for_credits(&mut self, until: i64, cx: &mut Context<Self>) {
        let said = format!(
            "Claude usage credits were charged, so Hub starts no Claude turn until {}. A ChatGPT model can go on \
             now.",
            crate::usage::clock_time(until, now())
        );
        let changed = self.push_error(said);
        self.changed(changed, cx);
        if self.pause.as_ref().is_none_or(Pause::is_limit) {
            self.pause = Some(Pause::limit(now(), Some(until), false));
            self.arm_pause(cx);
            cx.emit(SaveThread);
        }
    }

    /// Pauses the thread for someone (`by`, such as a bot pausing a ticket's
    /// work): stops its turn if one runs, as Stop does, and holds it and what's
    /// sent to it until it's resumed ([`Self::resume_pause`]) or `until`
    /// comes. It takes the place of a usage limit's pause.
    pub fn pause_for(&mut self, by: PausedBy, until: Option<i64>, cx: &mut Context<Self>) {
        // Cut off before: a turn the app's restart is to pick up again or a failed one waiting for its
        // next try (stopping drops both), or a usage pause's.
        let cut_off = self.interrupted
            || self.restart_message.is_some()
            || self.retry.is_some()
            || self.pause.as_ref().is_some_and(|pause| pause.interrupted);
        let interrupted = self.stop_by(&by, cx) || cut_off;
        self.end_pause(cx);
        tracing::info!(thread = %self.id, ?until, by = %by.name, "Paused");
        let until = until.filter(|until| *until > now());
        self.pause = Some(Pause { by: Some(by), ..Pause::limit(now(), until, interrupted) });
        let steps = self.delivery.stopped();
        self.run(steps, cx);
        self.arm_pause(cx);
        cx.emit(SaveThread);
        cx.notify();
    }

    /// Ends someone's pause: the turn it cut off goes on (the agent is told
    /// to carry on where it left off), then what waited. Returns whether
    /// someone's pause held it.
    pub fn resume_pause(&mut self, cx: &mut Context<Self>) -> bool {
        self.lift_pause(true, cx)
    }

    /// [`Self::resume_pause`], `asked` by someone or as its time came.
    fn lift_pause(&mut self, asked: bool, cx: &mut Context<Self>) -> bool {
        let Some(pause) = self.pause.clone().filter(|pause| !pause.is_limit()) else { return false };
        self.end_pause(cx);
        tracing::info!(thread = %self.id, "Pause lifted");
        self.forget_restart();
        if pause.interrupted && self.passes_to().is_some() {
            self.interrupted = true;
            Self::pass_on(asked, cx);
            cx.emit(SaveThread);
            cx.notify();
            return true;
        }
        self.asked = asked;
        let steps = if pause.interrupted {
            self.interrupted = false;
            // On its own, as after a usage limit: what waited goes once that turn has finished.
            self.delivery.deliver_alone(Queued {
                id: message_id(),
                text: RESUME_MESSAGE.to_owned(),
                attachments: Vec::new(),
                images: Vec::new(),
                origin: self.goes_on_as(),
                cards: Vec::new(),
                pauses: Vec::new(),
            })
        } else {
            self.delivery.release()
        };
        cx.emit(SaveThread);
        self.run(steps, cx);
        self.asked = false;
        cx.notify();
        true
    }

    /// Starts waiting for the pause to go: for a usage limit, a short tick on
    /// the wall clock, and the agent's usage followed as it's read; for
    /// someone's pause, its time, if it has one.
    fn arm_pause(&mut self, cx: &mut Context<Self>) {
        let Some(pause) = self.pause.clone() else { return };
        if !pause.is_limit() {
            self.resume_after = 0;
            self.next_usage_read = i64::MAX;
            self.usage_watch = None;
            self.resume_timer = None;
            if pause.until.is_some() {
                self.schedule_resume(false, cx);
            }
            return;
        }
        let runner = cx.weak_entity();
        let paused = &mut cx.default_global::<LimitResumes>().paused;
        if !paused.contains(&runner) {
            paused.push(runner);
        }
        // Refused again after going on by itself: longer each time, up to an hour.
        let backoff = if self.auto_resumes > 0 {
            (LIMIT_CHECK << self.auto_resumes.saturating_sub(1).min(4)).min(3600)
        } else {
            0
        };
        self.resume_after = pause.since + backoff;
        // A little after the reset, so the agent has reset it too.
        self.next_usage_read =
            pause.until.map_or(pause.since + LIMIT_CHECK, |until| until + LIMIT_GRACE).max(self.resume_after);
        self.usage_watch =
            UsageBook::global(cx).map(|book| cx.observe(&book, |this: &mut Self, _, cx| this.check_pause(cx)));
        self.schedule_resume(false, cx);
    }

    /// Looks at the pause again within [`LIMIT_TICK`], or sooner when its time
    /// comes sooner. The timer's clock stops while the machine sleeps, the wall
    /// clock doesn't: a short tick finds the limit gone soon after it wakes.
    fn schedule_resume(&mut self, ready: bool, cx: &mut Context<Self>) {
        let Some(pause) = &self.pause else { return };
        // A limit's reset a little later, so the agent has reset it too; someone's time as it is.
        let grace = if pause.is_limit() { LIMIT_GRACE } else { 0 };
        let due =
            self.next_usage_read.min(pause.until.map_or(i64::MAX, |until| (until + grace).max(self.resume_after)));
        let wait = if ready { LIMIT_TICK } else { (due - now()).clamp(1, LIMIT_TICK) };
        let wait = Duration::from_secs(u64::try_from(wait).unwrap_or(1));
        self.resume_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, Self::check_pause);
        }));
    }

    /// Whether the limit that paused the thread is gone at `now`: its reset
    /// time has come and a fresh read of the agent's usage doesn't say
    /// otherwise, or a read since the pause says the agent takes work again.
    fn limit_gone(&self, pause: &Pause, now: i64, cx: &App) -> bool {
        let status = UsageBook::global(cx)
            .and_then(|book| self.usage_plan().and_then(|plan| book.read(cx).status(plan).cloned()))
            .filter(|status| status.read_at > pause.since);
        let still_limited = status.as_ref().is_some_and(|status| status.is_limited(now));
        let takes_work = status.is_some_and(|status| !status.is_limited(now));
        if self.credit_hold(cx).is_some() {
            return false;
        }
        match pause.until {
            Some(until) if now >= until + LIMIT_GRACE => !still_limited,
            // Before its reset time, unless going on early was already refused.
            Some(_) => takes_work && self.auto_resumes == 0,
            None => takes_work,
        }
    }

    fn ready_after_limit(&self, pause: &Pause, now: i64, cx: &App) -> bool {
        if !pause.is_limit() {
            return false;
        }
        // Who takes over runs on the same provider's plan, so its limit counts for them too.
        !self.waits_for_someone(pause)
            && now >= self.resume_after
            && (self.offered() || self.passes_to().is_some())
            && self.limit_gone(pause, now, cx)
    }

    /// Whether the thread's agent is there.
    fn offered(&self) -> bool {
        self.agents.get(self.active).is_some_and(agents::offered)
    }

    /// Why the thread doesn't go on with its agent, when it doesn't: "Codex isn't installed".
    pub fn why_not_offered(&self) -> Option<String> {
        let agent = self.agents.get(self.active)?;
        if !agents::offered(agent) {
            return Some(format!("{} isn't installed", agent.kind.name()));
        }
        self.successor().map(|to| format!("Bots run on {}", to.name()))
    }

    /// Who takes over the thread: from an agent that isn't there, and from any
    /// but Agent Hub's own in a bot's.
    pub fn successor(&self) -> Option<AgentKind> {
        let kind = self.agent_kind()?;
        if self.bot.is_some() {
            return agents::bots_successor(kind, &self.agents);
        }
        agents::successor(kind, &self.agents)
    }

    /// Who a thread with a conversation passes to: one not started yet just
    /// starts on who takes over.
    pub fn passes_to(&self) -> Option<AgentKind> {
        self.successor().filter(|_| !self.transcript.is_empty())
    }

    /// Whether another agent may go on here: by itself only in Full access,
    /// as it may be one that never asks; else only when someone asked.
    fn may_go_on(asked: bool) -> bool {
        asked || permission_mode() == PermissionMode::FullAccess
    }

    /// Whether the work a pause holds waits for someone to ask for it, rather
    /// than going on by itself with another agent.
    fn waits_for_someone(&self, pause: &Pause) -> bool {
        self.passes_to().is_some() && !Self::may_go_on(false) && self.has_limit_work(pause)
    }

    /// Asks the workspace to carry the thread on with who takes over, when it may.
    fn pass_on(asked: bool, cx: &mut Context<Self>) -> bool {
        if !Self::may_go_on(asked) {
            return false;
        }
        // Once the runner is there to be heard: a thread may pass on as it's made.
        let runner = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = runner.update(cx, |_, cx| cx.emit(PassOn));
        });
        true
    }

    /// What the thread's work is on Agent Hub's own agent: its own model there,
    /// or the nearest of the same provider, or why there's none ([`agents::moved`]).
    fn moved(&self, cx: &App) -> Result<AgentSpec, String> {
        // A bot that has moved already says its own.
        let bot = self.bot.as_ref().and_then(|bot| bot.store.get(&bot.id));
        if let Some(bot) = bot.filter(|bot| bot.agent == AgentKind::Hub) {
            return Ok(AgentSpec { kind: bot.agent, model: bot.model, effort: bot.effort });
        }
        let work = if self.planner {
            agents::Use::Plan
        } else if self.task_party.is_some() {
            agents::Use::Ticket { strongest: false }
        } else {
            agents::Use::Chat
        };
        let kind = self.agent_kind().unwrap_or(AgentKind::Hub);
        let model = self.model_choice.clone().or_else(|| self.reported_model());
        let spec = AgentSpec { kind, model, effort: self.effort_choice.clone() };
        agents::moved(&spec, self.catalog.read(cx).models_of(AgentKind::Hub), work)
    }

    /// With whom the thread goes on as its next message is sent, its agent no
    /// longer offered, or why it can't yet.
    pub fn goes_on_with(&self, cx: &App) -> Option<Result<ContinueWith, String>> {
        let agent = self.passes_to()?;
        if let Some(AgentSpec { model, effort, .. }) = self.runs_next.clone() {
            return Some(Ok(ContinueWith { agent, model, effort, reason: None }));
        }
        let with = |spec: AgentSpec| ContinueWith { agent, model: spec.model, effort: spec.effort, reason: None };
        Some(self.moved(cx).map(with))
    }

    /// Whom to carry the thread on with now, as [`PassOn`] asked: nobody once
    /// it has. A done thread is reopened for what came for it.
    pub fn take_over(&mut self, cx: &App) -> Option<Result<ContinueWith, String>> {
        let to = self.goes_on_with(cx)?;
        if to.is_ok() {
            self.finished_at = None;
        }
        Some(to)
    }

    /// Sends what `send` sends as asked for by someone, such as by starting a ticket.
    pub fn as_asked(&mut self, cx: &mut Context<Self>, send: impl FnOnce(&mut Self, &mut Context<Self>)) {
        self.asked = true;
        send(self, cx);
        self.asked = false;
    }

    fn has_limit_work(&self, pause: &Pause) -> bool {
        self.goes_on_with_turn(pause) || self.has_queued_limit_work()
    }

    /// Whether the turn the limit refused goes on once it's gone: a bot's only
    /// if it owes the user an answer, as an update can wait for the next one.
    fn goes_on_with_turn(&self, pause: &Pause) -> bool {
        pause.interrupted
            && (self.bot.is_none()
                || self.cut_off_reply()
                || ar_agents::transcript::owes_answer(&self.transcript.items))
    }

    fn has_queued_limit_work(&self) -> bool {
        self.delivery.has_deliverable_notices()
            || self
                .delivery
                .pending()
                .any(|message| message.pauses.is_empty() || render_pause_notices(message.clone()).is_some())
    }

    /// Releases an idle thread when its limit lifts. Work that waited gets a
    /// slot in the shared schedule.
    fn check_pause(&mut self, cx: &mut Context<Self>) {
        let Some(pause) = self.pause.clone() else { return };
        let now = now();
        if !pause.is_limit() {
            // Someone's pause: until it's resumed, or its time comes.
            if pause.until.is_some_and(|until| now >= until) {
                // Cut-off work for another agent waits to be resumed, unless it may go on by itself.
                if !self.waits_for_someone(&pause) {
                    self.lift_pause(false, cx);
                }
            } else if pause.until.is_some() {
                self.schedule_resume(false, cx);
            }
            return;
        }
        // The agent's usage can say when it resets only after the turn it refused.
        if pause.until.is_none()
            && let (Some(book), Some(plan)) = (UsageBook::global(cx), self.usage_plan())
            && let Some(until) = book.read(cx).status(plan).and_then(|status| status.limited_until(now))
            && until > now
        {
            self.pause = Some(Pause { until: Some(until), ..pause });
            self.arm_pause(cx);
            cx.emit(SaveThread);
            cx.notify();
            return;
        }
        if self.ready_after_limit(&pause, now, cx) {
            if !self.has_limit_work(&pause) {
                self.resume_after_limit(false, cx);
            } else if self.auto_resumes >= MAX_AUTO_RESUMES {
                // Refused every time: the user goes on when they choose.
                tracing::info!(thread = %self.id, "Waiting for the user after repeated usage limits");
                self.resume_timer = None;
                self.usage_watch = None;
            } else {
                // Inspect all runners once this runner's update has returned.
                cx.defer(LimitResumes::resume_next);
                self.schedule_resume(true, cx);
            }
            return;
        }
        if (self.offered() || self.passes_to().is_some()) && now >= self.next_usage_read {
            self.next_usage_read = now + LIMIT_CHECK;
            Self::refresh_usage(self.usage_plan(), cx);
        }
        self.schedule_resume(false, cx);
    }

    /// Goes on past a usage limit's pause for someone other than the user,
    /// such as a bot messaging the thread or moving its task into
    /// development: as Resume now does, when the agent's usage says it isn't
    /// limited. Else the usage is read again, and a read saying the limit is
    /// gone lets the thread go on by itself.
    pub fn go_on_if_free(&mut self, cx: &mut Context<Self>) -> GoOn {
        let Some(pause) = self.pause.clone() else { return GoOn::NotPaused };
        let now = now();
        if !pause.is_limit() {
            // Someone paused it: it waits to be resumed, whoever sends it something.
            return GoOn::Held { label: pause.label_for_agents(), until: pause.until.filter(|until| *until > now) };
        }
        if self.waits_for_someone(&pause) {
            let label = self.why_not_offered().unwrap_or_default();
            return GoOn::Held { label, until: None };
        }
        if let Some(until) = self.credit_hold(cx) {
            return GoOn::Limited { until: Some(until) };
        }
        let status = UsageBook::global(cx)
            .and_then(|book| self.usage_plan().and_then(|plan| book.read(cx).status(plan).cloned()))
            // What the agent said as the limit stopped it, or since.
            .filter(|status| status.read_at >= pause.since);
        let limited = status
            .as_ref()
            .map_or_else(|| pause.until.is_none_or(|until| until > now), |status| status.is_limited(now));
        if limited {
            Self::refresh_usage(self.usage_plan(), cx);
            let said = status.and_then(|status| status.limited_until(now));
            let until = said.or(pause.until).filter(|until| *until > now);
            return GoOn::Limited { until };
        }
        self.auto_resumes = 0;
        self.resume_after_limit(false, cx);
        GoOn::WentOn
    }

    /// Has `plan`'s usage read again.
    fn refresh_usage(plan: Option<Provider>, cx: &mut Context<Self>) {
        if let Some((book, plan)) = UsageBook::global(cx).zip(plan) {
            book.update(cx, |book, cx| book.refresh(plan, cx));
        }
    }

    /// Continues a cut-off chat turn or releases the messages that waited.
    fn resume_after_limit(&mut self, asked: bool, cx: &mut Context<Self>) {
        let Some(pause) = self.pause.clone().filter(Pause::is_limit) else { return };
        self.end_pause(cx);
        self.asked = asked;
        self.go_on_after_limit(&pause, cx);
        self.asked = false;
    }

    /// What [`Self::resume_after_limit`] sends once `pause` is over.
    fn go_on_after_limit(&mut self, pause: &Pause, cx: &mut Context<Self>) {
        let cut_off = self.goes_on_with_turn(pause);
        if cut_off && self.passes_to().is_some() {
            // The handoff stands for the message to go on.
            self.interrupted = true;
            Self::pass_on(self.asked, cx);
            cx.emit(SaveThread);
            return;
        }
        let steps = if cut_off {
            // Not kept over a restart, which the pause may have outlasted.
            let origin = self.goes_on_as();
            self.answer_owed |= self.bot.is_some() && origin == Origin::App;
            self.delivery.deliver_alone(Queued {
                id: message_id(),
                text: LIMIT_CONTINUE_MESSAGE.to_owned(),
                attachments: Vec::new(),
                images: Vec::new(),
                origin,
                cards: Vec::new(),
                pauses: Vec::new(),
            })
        } else {
            self.limit_reset_note = self.has_queued_limit_work();
            self.delivery.release_after_limit()
        };
        tracing::info!(thread = %self.id, "Usage limit pause lifted");
        cx.emit(SaveThread);
        self.run(steps, cx);
    }

    /// Takes back the line saying the thread went on after its usage limit
    /// reset when the limit refused that at once, with nothing after it but
    /// the limit's error: it didn't go on. Returns where it was.
    fn take_back_going_on(&mut self) -> Option<usize> {
        let items = &self.transcript.items;
        let at = items.iter().rposition(|item| !matches!(item, Item::Error { .. }))?;
        let Item::User { text, origin, .. } = &items[at] else { return None };
        if AppPrompt::of(text, *origin) != Some(AppPrompt::LimitReset) {
            return None;
        }
        self.transcript.items.remove(at);
        // Saved as it went: what's saved from there goes, and what follows it is saved again.
        self.cut_saved(at, &ar_data::Actor::App);
        if at < self.transcript.items.len() {
            self.unsaved_from = Some(self.unsaved_from.map_or(at, |from| from.min(at)));
        }
        if self.context_format().is_some() {
            // The last entry left is where the conversation can be taken back to now.
            let unsaved = self.unsaved_entries.last().map(|stored| stored.entry.id.clone());
            self.transcript.checkpoint = unsaved.or_else(|| {
                let last = crate::data::database().read(|read| thread_data::last_entry(read, &self.id));
                last.inspect_err(|err| tracing::error!("Could not read the agent's conversation: {err}")).ok().flatten()
            });
        }
        Some(at)
    }

    /// Forgets the pause, such as when the user goes on or the task moved to another agent.
    fn end_pause(&mut self, cx: &mut Context<Self>) {
        if self.pause.take().is_some() {
            let runner = cx.weak_entity();
            cx.default_global::<LimitResumes>().paused.retain(|paused| *paused != runner);
        }
        self.resume_timer = None;
        self.usage_watch = None;
    }

    /// Stops waiting for the usage limit; what waits stays held for the user.
    pub fn cancel_pause(&mut self, cx: &mut Context<Self>) {
        if self.pause.is_some() {
            self.end_pause(cx);
            cx.emit(SaveThread);
            cx.notify();
        }
    }

    /// A test hook for screenshots (debug builds): a turn running.
    #[cfg(debug_assertions)]
    pub fn test_busy(&mut self, cx: &mut Context<Self>) {
        self.transcript.busy = true;
        cx.notify();
    }

    /// Pauses the thread as a usage limit would, for screenshots.
    #[cfg(debug_assertions)]
    pub fn test_pause(&mut self, cx: &mut Context<Self>) {
        let changed = self.push_error("You've hit your session limit · resets 5pm (UTC)".to_owned());
        self.add_hint();
        self.changed(changed, cx);
        self.pause_for_limit(Some(now() + 2 * 3600 + 10 * 60), self.transcript.busy, cx);
    }

    /// The last message ([`Transcript::last_message_index`]) as it was sent:
    /// with its files when the user sent it in this run of the app, else with
    /// its images.
    pub fn last_message(&self) -> Option<Queued> {
        let at = self.transcript.last_message_index()?;
        let Item::User { text, images, origin, cards, .. } = &self.transcript.items[at] else {
            return None;
        };
        if let Some(sent) = self.last_sent.as_ref().filter(|sent| &sent.text == text && sent.origin == *origin) {
            return Some(sent.clone());
        }
        Some(Queued {
            id: String::new(),
            text: text.clone(),
            attachments: Vec::new(),
            images: images.clone(),
            origin: *origin,
            cards: cards.clone(),
            pauses: Vec::new(),
        })
    }

    /// Takes back the user's message at `index` and everything after it, in
    /// the thread and in the agent's conversation, which the next message
    /// resumes from just before it. Ends the session (stopping a turn that
    /// runs) and returns the message, to edit; `None`, changing nothing, when
    /// the agent's conversation can't be taken back to it.
    pub fn rewind(&mut self, index: usize, cx: &mut Context<Self>) -> Option<Queued> {
        if !self.operators("take a message back") {
            return None;
        }
        self.take_back(index, &ar_data::Actor::Operator, cx)
    }

    /// [`Self::rewind`], by `actor`.
    fn take_back(&mut self, index: usize, actor: &ar_data::Actor, cx: &mut Context<Self>) -> Option<Queued> {
        let message = match self.transcript.items.get(index) {
            Some(Item::User { text, images, .. }) if self.transcript.rewind_point(index).is_some() => {
                let sent = self.last_sent.as_ref().filter(|sent| &sent.text == text);
                sent.cloned().unwrap_or_else(|| Queued {
                    id: String::new(),
                    text: text.clone(),
                    attachments: Vec::new(),
                    images: images.clone(),
                    origin: Origin::User,
                    cards: Vec::new(),
                    pauses: Vec::new(),
                })
            }
            _ => return None,
        };
        // The updates that went along with it.
        let updates = match self.transcript.items.get(index + 1) {
            Some(Item::User { text, origin, cards, .. }) if !origin.is_user() => {
                NoticeBatch::sent(&message_id(), notice_clock(), *origin, text, cards)
            }
            _ => None,
        };
        // The agent picks the conversation up again from the rewind point, in a new process.
        self.finish_routing_turn(false, cx);
        self.stop_listening();
        self.session = None;
        (self.sdk, self.first) = (None, None);
        self.handoff = None;
        self.stopping = false;
        self.interrupted = false;
        self.forget_restart();
        self.delivery.ended();
        let rewind = self.transcript.rewind(index)?;
        self.resume_at = match rewind {
            Rewind::After(id) => Some(id),
            Rewind::Start => None,
        };
        self.cut_saved(index, actor);
        if let Some(updates) = updates {
            self.delivery.put_back_notices(updates);
            self.save_queue();
            self.arm_notice_timer(cx);
        }
        cx.emit(ItemsChanged(index));
        cx.emit(SaveThread);
        cx.notify();
        Some(message)
    }

    /// Whether the thread's last turn was cut short, by the app quitting or
    /// its agent ending, and can go on with [`Self::carry_on`].
    pub fn is_interrupted(&self) -> bool {
        self.interrupted && !self.transcript.busy && !self.is_done() && !self.transcript.holds_questions()
    }

    /// Asks the agent to go on with the turn that was cut short, resuming its
    /// session, before what waits.
    pub fn carry_on(&mut self, cx: &mut Context<Self>) {
        if !self.is_interrupted() || !self.operators("continue it") {
            return;
        }
        if self.restart_message.is_some() {
            self.resume_cut_off(true, cx);
        } else {
            self.as_asked(cx, |this, cx| this.continue_turn(CARRY_ON_MESSAGE.to_owned(), cx));
        }
    }

    /// Gives up the resume after a restart, which something else takes the
    /// place of: the questions that waited for it are cut short.
    fn forget_restart(&mut self) {
        self.restart_message = None;
        self.transcript.drop_held();
    }

    /// Resumes the session interrupted by shutdown before delivering its
    /// queue, once the questions it asked have been answered. Whether it did.
    pub fn resume_after_restart(&mut self, cx: &mut Context<Self>) -> bool {
        self.resume_cut_off(false, cx)
    }

    /// [`Self::resume_after_restart`], `asked` by someone or by the app itself.
    fn resume_cut_off(&mut self, asked: bool, cx: &mut Context<Self>) -> bool {
        if let Some(first) = self.transcript.first_held() {
            // Saved as held, for another restart before they're answered.
            self.changed(first, cx);
            cx.emit(SaveThread);
            return false;
        }
        if self.restart_message.is_some() && self.passes_to().is_some() {
            // The handoff stands for the message to go on, the answers with it.
            return Self::pass_on(asked, cx);
        }
        let Some(mut text) = self.restart_message.take() else { return false };
        // Save the old calls as interrupted. Only live requests from the
        // resumed CLI should be actionable or kept for another restart.
        let first = self.transcript.items.iter().position(|item| {
            matches!(item, Item::Tool(tool) if tool.waiting().is_none()
                && matches!(tool.status, ToolStatus::Interrupted | ToolStatus::Held(_)))
        });
        text.push_str(&held_note(&self.transcript.take_held_decisions()));
        if let Some(first) = first {
            self.changed(first, cx);
        }
        self.continue_turn(text, cx);
        true
    }

    fn continue_turn(&mut self, text: String, cx: &mut Context<Self>) {
        self.interrupted = false;
        let message = Queued {
            id: message_id(),
            text,
            attachments: Vec::new(),
            images: Vec::new(),
            origin: self.goes_on_as(),
            cards: Vec::new(),
            pauses: Vec::new(),
        };
        let steps = self.delivery.deliver_first(message);
        self.run(steps, cx);
        cx.emit(SaveThread);
    }

    /// Runs the thread's last turn again, after it failed or was stopped, as
    /// [`Again`] has it; what waits goes after it.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        if !self.operators("retry it") {
            return;
        }
        let Some(again) = self.again() else { return };
        self.moved = now();
        self.finished_at = None;
        self.end_pause(cx);
        self.retry_attempts = 0;
        if self.last_message().is_some_and(|last| last.origin == Origin::User) {
            self.wait.ask(Instant::now());
        }
        self.as_asked(cx, |this, cx| this.go_again(again, cx));
    }

    /// Whether there's a failed or stopped turn at the thread's end to try again.
    pub fn can_retry(&self) -> bool {
        self.again().is_some()
    }

    /// How the failed or stopped turn that ends the thread goes on; `None` without one.
    fn again(&self) -> Option<Again> {
        let items = &self.transcript.items;
        let end = failure_start(items);
        if end == items.len() {
            return None;
        }
        let waits = self.delivery.pending().next().is_some();
        let Some(at) = self.transcript.last_message_index() else {
            // Nothing was sent yet, or it's further back than what's at hand.
            let began = self.transcript.offset > 0 || end > 0;
            return if waits { Some(Again::Release) } else { began.then_some(Again::CarryOn) };
        };
        let Item::User { text, attachments, origin, .. } = &items[at] else { return None };
        // The updates that went along with it go again with it.
        let along = usize::from(matches!(items.get(at + 1), Some(Item::User { text, origin, cards, .. })
            if !origin.is_user() && ar_agents::delivery::is_batch(text, cards)));
        let turn = &items[(at + 1 + along).min(end)..end];
        // That turn went through: what failed is the start of the one for what waits.
        if waits && matches!(turn.last(), Some(Item::Agent { ends_turn: true, .. })) {
            return Some(Again::Release);
        }
        let only_words = |item: &Item| {
            matches!(item, Item::Agent { ends_turn: false, .. } | Item::Thinking { .. } | Item::Error { .. })
        };
        // Since a restart, its files are only known to the agent, by their names here; as is
        // what a restart's own message told it besides what shows.
        let whole = (attachments.is_empty()
            || self.last_sent.as_ref().is_some_and(|sent| sent.text == *text && sent.origin == *origin))
            && AppPrompt::of(text, *origin) != Some(AppPrompt::Restarted);
        let in_place = whole && turn.iter().all(only_words) && self.transcript.rewind_point(at).is_some();
        Some(if in_place { Again::InPlace(at) } else { Again::CarryOn })
    }

    /// Has the turn that ends the thread go on as `again` says. The line
    /// saying it failed or was stopped goes.
    fn go_again(&mut self, again: Again, cx: &mut Context<Self>) {
        self.retry_shown = false;
        if let Again::InPlace(at) = again {
            self.start_over_turn(at, cx);
            return;
        }
        // Not kept over a restart, which the wait may have outlasted.
        self.answer_owed |= self.bot.is_some() && ar_agents::transcript::owes_answer(&self.transcript.items);
        let end = failure_start(&self.transcript.items);
        self.transcript.items.truncate(end);
        self.drop_saved(end);
        cx.emit(ItemsChanged(end));
        if matches!(again, Again::CarryOn) {
            self.continue_turn(CARRY_ON_MESSAGE.to_owned(), cx);
        } else {
            let steps = self.delivery.release();
            self.run(steps, cx);
            cx.emit(SaveThread);
        }
    }

    /// Takes back the message at `at` with what followed it, in the thread and
    /// in the agent's conversation, and sends it again as what it was: both have it once.
    fn start_over_turn(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(last) = self.last_message() else { return };
        let message = Queued { id: message_id(), origin: last.origin.unsettled(), ..last };
        if self.take_back(at, &ar_data::Actor::App, cx).is_none() {
            return;
        }
        // Saved as waiting until its session has it: it's nowhere else now.
        let _ = self.delivery.stopped();
        self.delivery.wait_first(message.clone());
        self.save_queue();
        let steps = self.delivery.release();
        if !self.run(steps, cx) && !self.delivery.pending().any(|waiting| waiting.id == message.id) {
            self.delivery.wait_first(message);
            self.save_queue();
        }
    }

    /// Sends a message from the app (a task, a comment, a review answer) as
    /// soon as the agent can take it.
    pub fn deliver(&mut self, text: String, origin: Origin, cx: &mut Context<Self>) {
        self.deliver_cards(text, origin, Vec::new(), cx);
    }

    pub fn deliver_cards(&mut self, text: String, origin: Origin, cards: Vec<MessageCard>, cx: &mut Context<Self>) {
        let message = Queued {
            id: message_id(),
            text,
            attachments: Vec::new(),
            images: Vec::new(),
            origin,
            cards,
            pauses: Vec::new(),
        };
        let steps = self.delivery.deliver(message);
        self.run(steps, cx);
        self.release_failed(cx);
        // Held by a usage limit that's gone by now: it goes on with this message rather than at the next tick.
        self.check_pause(cx);
    }

    pub fn has_bot_status(&self, group: &str) -> bool {
        self.delivery.notices().is_some_and(|batch| batch.has_status(group))
    }

    pub fn queue_bot_notice(&mut self, notice: BotNotice, cx: &mut Context<Self>) {
        self.delivery.queue_notice(message_id, notice_clock(), notice);
        self.release_failed(cx);
        self.save_queue();
        self.arm_notice_timer(cx);
    }

    /// Takes persisted feedback into the thread queue before trying the CLI.
    pub fn accept_review_feedback(
        &mut self,
        delivery: &ar_tasks::review_delivery::Incoming,
        card: MessageCard,
        cx: &mut Context<Self>,
    ) -> Result<(), ar_data::Error> {
        use ar_tasks::review_delivery::{Kind, Take};

        let feedback = &delivery.feedback;
        let hub = crate::data::database();
        let repo = self.cwd.clone();
        let thread = self.id.clone();
        if feedback.kind == Kind::Batched {
            let at = notice_clock();
            let id = delivery.id.clone();
            let notice = BotNotice {
                group: feedback.review.to_string(),
                origin: Origin::Task,
                card,
                kind: NoticeKind::ReviewComment,
            };
            let notices = Some(match self.delivery.pending_notices() {
                Some(mut batch) => {
                    batch.push(at, notice.clone());
                    batch
                }
                None => NoticeBatch::new(id.clone(), at, notice.clone()),
            });
            let queue = ThreadAction::SaveNotices { repo, thread, notices: notices.clone() };
            hub.apply(&ar_data::Actor::App, &Take { id: &id, queue: Some(&queue) })?;
            self.saved_notices = notices;
            self.delivery.queue_notice(|| id, at, notice);
            self.release_failed(cx);
            self.arm_notice_timer(cx);
        } else {
            let message = Queued {
                id: delivery.id.clone(),
                text: feedback.text.clone(),
                attachments: Vec::new(),
                images: Vec::new(),
                origin: match feedback.kind {
                    Kind::Round => Origin::ReviewRound,
                    Kind::Quiet => Origin::ReviewComment { review: feedback.review.0, folded: None },
                    _ => Origin::Task,
                },
                cards: if feedback.kind == Kind::Quiet { Vec::new() } else { vec![card] },
                pauses: Vec::new(),
            };
            let queue = ThreadAction::Enqueue { repo, thread, message: message.clone() };
            hub.apply(&ar_data::Actor::App, &Take { id: &delivery.id, queue: Some(&queue) })?;
            self.saved_queue.0.push(message.clone());
            let steps = self.delivery.deliver(message);
            self.run(steps, cx);
            self.release_failed(cx);
            self.check_pause(cx);
        }
        Ok(())
    }

    fn arm_notice_timer(&mut self, cx: &mut Context<Self>) {
        self.notice_timer = self.delivery.notices().map(|batch| {
            let millis = u64::try_from(batch.deadline().saturating_sub(notice_clock())).unwrap_or(0);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(millis)).await;
                let _ = this.update(cx, Self::wake_notices);
            })
        });
    }

    fn wake_notices(&mut self, cx: &mut Context<Self>) {
        self.notice_timer = None;
        if self.bot.as_ref().is_some_and(|bot| bot.store.get(&bot.id).is_none()) {
            self.delivery.restore_notices(None);
            self.save_notices();
            return;
        }
        let now = notice_clock();
        if self.delivery.notices().is_some_and(|batch| now < batch.deadline()) {
            self.arm_notice_timer(cx);
            return;
        }
        let steps = self.delivery.wake_notices(now);
        self.run(steps, cx);
        self.check_pause(cx);
    }

    fn save_notices(&mut self) {
        let notices = self.delivery.pending_notices();
        if notices == self.saved_notices {
            return;
        }
        let action =
            ThreadAction::SaveNotices { repo: self.cwd.clone(), thread: self.id.clone(), notices: notices.clone() };
        match crate::data::database().apply(&ar_data::Actor::App, &action) {
            Ok(_) => self.saved_notices = notices,
            Err(err) => tracing::error!("Could not save the thread's waiting notices: {err}"),
        }
    }

    /// Collect near-simultaneous pauses even when the recipient is idle. After
    /// this window, Delivery holds them until it can send a turn.
    pub fn queue_pause_notice(&mut self, group: String, notice: PauseNotice, cx: &mut Context<Self>) {
        if self.bot.is_some() {
            self.queue_bot_notice(
                BotNotice { group, origin: notice.origin, card: notice.card.clone(), kind: NoticeKind::Pause(notice) },
                cx,
            );
            return;
        }
        let first = self.pause_notices.is_empty();
        self.pause_notices.push(notice);
        if first {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = this.update(cx, Self::queue_pause_batches);
            })
            .detach();
        }
    }

    fn queue_pause_batches(&mut self, cx: &mut Context<Self>) {
        let notices = std::mem::take(&mut self.pause_notices);
        if self.bot.as_ref().is_some_and(|bot| bot.store.get(&bot.id).is_none()) {
            return;
        }
        let origin =
            if notices.iter().any(|notice| notice.origin == Origin::Task) { Origin::Task } else { Origin::Thread };
        let message = Queued {
            id: message_id(),
            text: String::new(),
            attachments: Vec::new(),
            images: Vec::new(),
            origin,
            cards: Vec::new(),
            pauses: notices,
        };
        let steps = self.delivery.deliver(message);
        self.run(steps, cx);
        self.release_failed(cx);
        self.check_pause(cx);
    }

    /// Sends a message from the app with `images` (files kept by the app,
    /// such as a task's), which go along as images for the agents that take
    /// them, as the user's do.
    pub fn deliver_images(&mut self, text: String, images: Vec<PathBuf>, origin: Origin, cx: &mut Context<Self>) {
        let message = Queued {
            id: message_id(),
            text,
            attachments: Vec::new(),
            images,
            origin,
            cards: Vec::new(),
            pauses: Vec::new(),
        };
        let steps = self.delivery.deliver(message);
        self.run(steps, cx);
        self.release_failed(cx);
    }

    /// The sign-in gate lets what waited go: it goes through the gate again, as it came.
    pub fn release_gated(&mut self, cx: &mut Context<Self>) {
        let steps = std::mem::take(&mut self.gated_steps);
        if !steps.is_empty() {
            self.run(steps, cx);
        }
    }

    /// Gives back what waited for the sign-in gate to the queue, for a thread that stops or ends.
    fn drop_gated(&mut self) {
        let steps = std::mem::take(&mut self.gated_steps);
        if steps.is_empty() {
            return;
        }
        self.delivery.ended();
        let _ = self.delivery.stopped();
        for step in steps.into_iter().rev() {
            if let Step::Send(message) = step {
                let original = self.delivery.original_message(&message).cloned();
                self.delivery.finish_notices(false);
                if let Some(mut message) = original {
                    if !message.pauses.is_empty() {
                        message.text.clear();
                        message.cards.clear();
                    }
                    self.delivery.wait_first(message);
                }
            }
        }
        self.awaiting_api = None;
    }

    /// Carries out the delivery's steps. False when the session couldn't start.
    fn run(&mut self, steps: Vec<Step>, cx: &mut Context<Self>) -> bool {
        let mut started = true;
        // Something sent to the agent takes the place of the retry (the retry's own message ended it already).
        if self.retry.is_some() && steps.iter().any(|step| matches!(step, Step::Start | Step::Send(_))) {
            self.end_retry();
        }
        // What came while a start or turn waits for the sign-in gate goes after it.
        if !self.gated_steps.is_empty() {
            self.gated_steps.extend(steps);
            return true;
        }
        let mut steps: std::collections::VecDeque<Step> = steps.into();
        if let Some(to) = self.successor()
            && steps.iter().any(|step| matches!(step, Step::Start))
        {
            let by_user = steps.iter().any(|step| matches!(step, Step::Send(message) if message.origin.is_user()));
            let asked = std::mem::take(&mut self.asked) || by_user;
            if !self.transcript.is_empty() {
                // It passes on first, and what was to be sent follows the handoff.
                steps.retain(|step| !matches!(step, Step::Start));
                self.keep_waiting(steps.pop_front(), true);
                Self::pass_on(asked, cx);
                self.save_queue();
                cx.notify();
                return true;
            }
            // Nothing to hand over yet: it starts on who takes over.
            if Self::may_go_on(asked)
                && let Some(index) = self.agents.iter().position(|agent| agent.kind == to)
                && let Ok(spec) = self.moved(cx)
            {
                (self.active, self.model_choice, self.effort_choice) = (index, spec.model, spec.effort);
                self.picked = true;
            }
        }
        let mut asked_gate = false;
        while let Some(step) = steps.pop_front() {
            if matches!(step, Step::Start) && !self.may_start(&mut steps, cx) {
                break;
            }
            if matches!(step, Step::Start | Step::Send(_)) && !std::mem::replace(&mut asked_gate, true) {
                match self.agent_kind().map(|kind| agents::runs_on(kind, self.turn_plan(cx))) {
                    Some(kind) if !crate::sign_in::admit(kind, cx) => {
                        tracing::info!(thread = %self.id, "Waiting for another Claude run to renew the sign-in");
                        self.gated_steps = std::iter::once(step).chain(steps).collect();
                        crate::sign_in::wait(kind, cx.weak_entity(), cx);
                        cx.notify();
                        return true;
                    }
                    Some(kind) => self.awaiting_api = Some(kind),
                    None => {}
                }
            }
            match step {
                Step::Start => {
                    let first = match steps.front() {
                        Some(Step::Send(message)) => self.delivery.shown(message).0.text.clone(),
                        _ => String::new(),
                    };
                    if !self.start_session(&first, cx) {
                        started = false;
                        self.turn_stopped = false;
                        // Queued work waits for another try. A message typed
                        // to start a turn stays in the message box.
                        self.keep_waiting(steps.pop_front(), self.limit_reset_note);
                        break;
                    }
                }
                Step::Send(message) => {
                    let sent = self.send_now(&message, cx);
                    self.delivery.finish_notices(sent);
                }
                Step::Steer(message) => {
                    let files = message.attachments.iter().cloned().map(Attachment::Path);
                    let attachments: Vec<Attachment> =
                        files.chain(message.images.iter().map(|path| image(path))).collect();
                    let sent =
                        self.session.as_ref().map(|session| session.steer(&message.id, &message.text, &attachments));
                    if let Some(Err(err)) = &sent {
                        tracing::warn!("Could not send a message into the turn: {err:#}");
                    }
                    // The agent can't take it now: it goes once the turn has finished.
                    if !matches!(sent, Some(Ok(true))) {
                        steps.extend(self.delivery.observe(&Event::Steered { id: message.id, taken: false }));
                    }
                }
                Step::Recall(id) => {
                    // Unless it's given back, it's taken in, and joins the conversation then.
                    if let Some(Err(err)) = self.session.as_ref().map(|session| session.recall(&id)) {
                        tracing::warn!("Could not ask the agent for a message back: {err:#}");
                    }
                }
                Step::Taken(message) => self.taken(message, cx),
            }
        }
        self.save_queue();
        // What was sent into the turn waits for its commands, which make way.
        self.make_way(cx);
        cx.notify();
        started
    }

    /// Holds what was to start a turn that doesn't start now: `send`, the
    /// step after [`Step::Start`], waits first in line, a message the user
    /// typed only when `keep_typed`.
    fn keep_waiting(&mut self, send: Option<Step>, keep_typed: bool) {
        self.delivery.ended();
        let _ = self.delivery.stopped();
        if let Some(Step::Send(message)) = send {
            let original = self.delivery.original_message(&message).cloned();
            self.delivery.finish_notices(false);
            if let Some(mut message) = original.filter(|message| message.origin != Origin::User || keep_typed) {
                if !message.pauses.is_empty() {
                    message.text.clear();
                    message.cards.clear();
                }
                self.delivery.wait_first(message);
            }
        }
    }

    /// Shows the message the agent took into its turn, where it took it in.
    fn taken(&mut self, message: Queued, cx: &mut Context<Self>) {
        self.finished_at = None;
        self.interrupted = false;
        self.handoff_put_off = false;
        if message.origin == Origin::User {
            self.last_sent = Some(message.clone());
        }
        if message.origin.is_user() {
            self.back_to_chat();
        }
        self.note_message(message.origin, &message.text);
        let labels = message.attachments.iter().cloned().map(|path| Attachment::Path(path).label()).collect();
        self.transcript.push_steered(message.text, labels, message.images, message.origin, message.cards);
        let changed = self.transcript.items.len() - 1;
        cx.emit(running_event(message.origin));
        self.changed(changed, cx);
        cx.emit(SaveThread);
    }

    /// The note a bot's turn starts with when its last update is still unread:
    /// its chat shows only the newest one, so the next should say the whole
    /// current state. Only for what isn't the user's (updates, notices,
    /// automations, replies from threads, a fresh session's handoff), in the
    /// bot's own thread.
    fn latest_note(&self, message: &Queued) -> Option<String> {
        self.bot.as_ref()?;
        let from_app = matches!(
            message.origin,
            Origin::Task | Origin::Worker | Origin::Thread | Origin::App | Origin::Command | Origin::ReviewRound
        );
        // A handoff starts a fresh session, or tells a chat it's now a bot, which goes on from its own words.
        let from_app = from_app
            || (message.origin == Origin::Handoff
                && matches!(self.transcript.items.last(), Some(Item::FreshSession { .. })));
        let app = |text: &str| message.origin == Origin::App && message.text.starts_with(text);
        if !from_app || app(RESTART_MESSAGE) || app(UNANSWERED_MESSAGE) {
            return None;
        }
        let now = jiff::Timestamp::now().as_second();
        let time = |at: Option<i64>| at.map(|at| crate::usage::clock_time(at, now));
        let items = &self.transcript.items;
        match ar_agents::transcript::unanswered_reply(items) {
            Some((reply, at)) => Some(unread_reply_note(reply, time(at))),
            None => ar_agents::transcript::answer_alone(items).map(|at| answered_note(time(at))),
        }
    }

    /// Whether the user's messages since the last finished turn still need
    /// an answer: a turn a bot ends without one is asked for it once.
    fn note_message(&mut self, origin: Origin, text: &str) {
        // A slash command is for the CLI, which may answer it without a word;
        // Agent Hub's own agent has only skills, which are messages like any.
        let command = text.starts_with('/') && self.agent_kind() != Some(AgentKind::Hub);
        if origin == Origin::User {
            self.wait.hear();
        }
        if origin.is_user() && !command {
            self.answer_owed = true;
        }
    }

    /// Counts how long the user waited, as `event` is the first the agent says to them: words
    /// or a question. A turn that ends without either was no answer, unless it's tried again.
    fn time_answer(&mut self, event: &Event, trying_again: bool) {
        let says = match event {
            Event::TextDelta(text) => !text.trim().is_empty(),
            Event::PermissionRequest(_) => true,
            Event::TurnFinished { .. } | Event::Exited { .. } if !trying_again => {
                self.wait.turn_ended();
                false
            }
            _ => false,
        };
        if says && let Some(after) = self.wait.answer(Instant::now()) {
            let by = if self.bot.is_some() { Answerer::Bot } else { Answerer::Chat };
            crate::app_usage::record(Count::Answered { by, after });
        }
    }

    /// Settles how the bot's turn that began at `start` ends, before the
    /// queue goes on: whether it left nothing to read, and if the user's
    /// message is still unanswered then, asks for the answer.
    fn end_bot_turn(&mut self, start: usize) {
        let items = &self.transcript.items;
        // Words before a last NO_REPLY answer the user, as the chat has it.
        let silent = ar_agents::transcript::ends_silently(&items[start..])
            && !(self.answer_owed && ar_agents::transcript::answered_operator(items));
        self.quiet_end = silent && !self.answer_owed;
        // Its background work or a command brings it back, and a message of theirs that waits gets its own turn.
        if silent
            && (self.background_work > 0
                || self.awaits_command
                || self.delivery.pending().any(|message| message.origin.is_user()))
        {
            return;
        }
        if std::mem::take(&mut self.answer_owed) && silent {
            self.delivery.wait_first(Queued {
                id: message_id(),
                text: UNANSWERED_MESSAGE.to_owned(),
                attachments: Vec::new(),
                images: Vec::new(),
                origin: Origin::App,
                cards: Vec::new(),
                pauses: Vec::new(),
            });
        }
    }

    /// Read the committed review, not the agent's claim that it replied or
    /// merely tried the tool. A comment on another review cannot count.
    fn own_review_comments(&self, review: u64) -> Option<usize> {
        use ar_tasks::model::{Actor, PullRequestChange, ThreadRef};
        let author = self.bot.as_ref().map_or_else(
            || Actor::Agent { thread: ThreadRef { repo: self.cwd.clone(), id: self.id.clone() } },
            |bot| Actor::Bot { id: bot.id.clone() },
        );
        let review = crate::data::database()
            .read(|read| ar_tasks::data::review(read, ar_tasks::PullRequestId(review)))
            .ok()
            .flatten()?;
        let request = &review.request;
        let overall = request.timeline.iter().filter(|event| {
            event.by == author && matches!(event.what, PullRequestChange::Comment { deleted: false, .. })
        });
        let inline = request
            .threads
            .iter()
            .flat_map(|thread| &thread.comments)
            .filter(|comment| comment.by == author && !comment.deleted);
        Some(overall.count() + inline.count())
    }

    fn send_now(&mut self, message: &Queued, cx: &mut Context<Self>) -> bool {
        self.follow_permission_mode();
        if self.session.is_none() {
            return false;
        }
        self.forget_restart();
        self.finished_at = None;
        self.interrupted = false;
        self.handoff_put_off = message.origin == Origin::Handoff;
        if message.origin == Origin::User {
            self.last_sent = self.delivery.original_message(message).cloned();
        }
        // Cut off by a restart, the turn still owes what its message asked for.
        if message.origin == Origin::App && message.text.starts_with(RESTART_MESSAGE) {
            let items = &self.transcript.items;
            let last = items.iter().rposition(|item| matches!(item, Item::User { origin, .. } if origin.is_user()));
            self.answer_owed |= last
                .is_some_and(|at| !items[at..].iter().any(|item| matches!(item, Item::Agent { ends_turn: true, .. })));
        }
        // The transcript shows what the user typed, and the updates that went with it apart.
        let (shown, updates) = self.delivery.shown(message);
        let (shown, updates) = (shown.clone(), updates.cloned());
        let (shown_origin, shown_text) = (shown.origin, shown.text.clone());
        let files = message.attachments.iter().cloned().map(Attachment::Path);
        let unheard = std::mem::take(&mut self.unheard).without(&shown);
        let images = unheard.images().chain(&message.images).map(|path| image(path));
        let attachments: Vec<Attachment> = files.chain(images).collect();
        let note_reset = self.limit_reset_note && !self.delivery.has_deliverable_notices();
        let mut text = String::new();
        if note_reset {
            text.push_str(LIMIT_RESET_NOTE);
            text.push('\n');
        }
        if let Some(note) = self.latest_note(message) {
            text.push_str(&note);
            text.push_str("\n\n");
        }
        text.push_str(&unheard.before(&message.text));
        self.review_comment_baseline = if let Origin::ReviewComment { review, .. } = message.origin {
            let id = ar_tasks::PullRequestId(review);
            let _ = write!(
                text,
                "\n\nIf this needs an answer, use pull_request_comment on {id}, naming no thread. \
                The user reads your answer on the pull request, not in this chat. End the turn with exactly NO_REPLY."
            );
            self.own_review_comments(review)
        } else {
            None
        };
        let (origin, note) = self.begin_addressed(shown.origin);
        if let Some(note) = note {
            let _ = write!(text, "\n\n{note}");
        }
        let Some(session) = &self.session else { return false };
        let sent = session.send(&text, &attachments);
        if note_reset && sent.is_ok() {
            self.limit_reset_note = false;
        }
        // A turn starting ends any usage pause: the agent takes work again.
        self.end_pause(cx);
        let mut changed = self.transcript.items.len();
        self.note_first(&text, &attachments, changed);
        if message.origin == Origin::Handoff {
            // What a bot wrote for its fresh session starts that session's first turn
            // without showing as a message: the (hidden) fresh session item holds it.
            self.transcript.busy = true;
        } else {
            let labels = shown.attachments.iter().cloned().map(|path| Attachment::Path(path).label()).collect();
            // Recovery can include tool inputs the agent needs to reissue requests.
            // Show the short notice alongside the actual request cards.
            let text = if AppPrompt::of(&shown.text, origin) == Some(AppPrompt::Restarted) {
                RESTART_MESSAGE.to_owned()
            } else {
                shown.text
            };
            self.transcript.push_user(text, labels, shown.images, origin, shown.cards);
            if let Some(updates) = updates {
                self.transcript.push_steered(updates.text, Vec::new(), Vec::new(), updates.origin, updates.cards);
            }
        }
        let accepted = sent.is_ok();
        if accepted {
            self.note_message(shown_origin, &shown_text);
        }
        match sent {
            Ok(()) => {
                if message.origin != Origin::Handoff {
                    self.begin_routing_turn(message.origin != Origin::Thread, cx);
                }
                cx.emit(running_event(message.origin));
            }
            Err(err) => {
                self.transcript.settle_review_turn(false, false);
                self.answering = None;
                self.transcript.busy = false;
                changed = changed.min(self.push_error(format!("{err:#}")));
                // The turn never started: hold what waits, as after a failed turn.
                self.delivery.observe(&Event::TurnFinished { error: Some(String::new()) });
            }
        }
        self.changed(changed, cx);
        cx.emit(SaveThread);
        accepted
    }

    /// Keeps the waiting messages with the thread, and whether they're held,
    /// so a restart doesn't lose them: what changed since the last save, as
    /// thread actions.
    pub fn save_queue(&mut self) {
        self.save_notices();
        let pending: Vec<&Queued> = self.delivery.pending().collect();
        // What waits for the SDK goes on by itself, after a restart too.
        let held = self.is_held();
        let (saved, was_held) = &self.saved_queue;
        let mut actions = Vec::new();
        // A message the user's next one joined is saved again, as it is now.
        let kept: Vec<&Queued> = saved.iter().filter(|saved| pending.contains(saved)).collect();
        // What stays keeps its place ahead of what's new; anything else is put in again in order.
        let in_order = pending.iter().zip(&kept).all(|(queued, saved)| queued == saved);
        for saved in saved {
            if !in_order || !kept.contains(&saved) {
                actions.push(ThreadAction::Dequeue { thread: self.id.clone(), message: saved.id.clone() });
            }
        }
        let first_new = if in_order { kept.len() } else { 0 };
        for queued in &pending[first_new..] {
            let message = (*queued).clone();
            actions.push(ThreadAction::Enqueue { repo: self.cwd.clone(), thread: self.id.clone(), message });
        }
        if held != *was_held {
            let thread = self.id.clone();
            actions.push(if held { ThreadAction::Hold { thread } } else { ThreadAction::Release { thread } });
        }
        let hub = crate::data::database();
        for action in actions {
            if let Err(err) = hub.apply(&ar_data::Actor::App, &action) {
                tracing::error!("Could not save the thread's waiting messages: {err}");
                return;
            }
        }
        self.saved_queue = (pending.into_iter().cloned().collect(), held);
    }

    /// Starts the thread's session, or resumes it; `message` is the one it
    /// starts with. Reports why it couldn't.
    fn start_session(&mut self, message: &str, cx: &mut Context<Self>) -> bool {
        let Some(agent) = self.agents.get(self.active).cloned() else { return false };
        if agent.is_missing() {
            let changed = self.push_error(format!("{} isn't installed.", agent.kind.name()));
            self.changed(changed, cx);
            return false;
        }
        // Charged to usage credits, the plan takes no turn of Agent Hub's own agent until it resets.
        if let Some(until) = self.credit_hold(cx) {
            self.hold_for_credits(until, cx);
            return false;
        }
        self.running_plan = self.turn_plan(cx);
        // The default model as it is now stays the thread's, whatever becomes the default later.
        if self.model_choice.is_none() && self.transcript.session_id.is_none() {
            self.model_choice = self.default_choice(cx);
        }
        // An agent whose conversation the app stores goes on from that.
        let context = match self.context_format().map(|format| self.stored_context(format, cx)) {
            Some(Ok(context)) => context,
            Some(Err(error)) => {
                let changed = self.push_error(error.clone());
                self.changed(changed, cx);
                cx.emit(ThreadEvent::Failed { error });
                return false;
            }
            None => Vec::new(),
        };
        // A worktree the app removed as the thread was done is made again from its branch.
        let restored = self.restore_worktree(cx);
        // A session that carried the thread on from another agent's runs where the thread
        // works, such as the worktree the first agent made; any other in the repo's folder.
        // A chat with no repo starts in its own folder, made the first time.
        if ar_store::settings::is_no_repo(&self.cwd)
            && let Some(folder) = &self.session_folder
            && let Err(err) = std::fs::create_dir_all(folder)
        {
            tracing::error!("Could not make the chat's folder {}: {err}", folder.display());
        }
        let own = agent.kind == AgentKind::Hub;
        if let Err(error) = self.ready_own_folder(message, cx) {
            let changed = self.push_error(error.clone());
            self.changed(changed, cx);
            cx.emit(ThreadEvent::Failed { error });
            return false;
        }
        // A checkpoint from before the agent ran over ACP names nothing it knows there.
        if !own && self.resume_at.as_deref().is_some_and(|at| !ar_acp::is_checkpoint(at)) {
            self.resume_at = None;
            let _ = self.start_over("it couldn't go back to before that message", cx);
            self.unheard = Unheard::of(&self.transcript.items);
        }
        // One from before the app made the worktrees is where it was last seen to work.
        let seen = (!own).then(|| self.folder.read(cx).path().to_path_buf());
        let launch_in = [self.session_folder.clone(), restored.clone(), seen];
        let launch_in = launch_in.into_iter().flatten().find(|folder| folder.is_dir());
        let launch_in = launch_in.unwrap_or_else(|| self.cwd.clone());
        let launch_in = launch_in.as_path();
        // A bot's sessions get the bot's tools, and start knowing who it is; an agent working
        // for a bot gets none to ask for a review: it completes, and the bot opens the review.
        let role = if self.bot.is_some() {
            ToolRole::Bot
        } else if self.works_for_bot() {
            ToolRole::Worker
        } else {
            ToolRole::Agent
        };
        self.tool_role = role;
        self.app_calls.clear();
        self.commands.end();
        // Its last handoff is the session's first message, or else part of what it starts knowing.
        let handed_over = self.transcript.began_with_handoff();
        let bot_prompt = self.bot.as_ref().and_then(|bot| bot.prompt(handed_over));
        // Its own agent has the user's MCP servers from the app too, their tools found by searching.
        let user = if own { crate::mcp::user_tools(&crate::data::hub(cx)) } else { crate::mcp::UserTools::default() };
        if user.unlisted {
            // A server from before its tools were kept: they're there from the next turn.
            crate::data::apply(ar_data::Actor::App, McpAction::Check, cx);
        }
        self.server_tools = user.routes;
        // An agent with no way to ask the user is given the app's.
        let asks = agents::adapter(agent.kind).is_some_and(|adapter| !adapter.asks_questions());
        // The app's tools for the agent: the workspace, its changes, and showing files.
        // The app runs its own agent's itself, without a server.
        let tools = std::env::current_exe().ok().filter(|_| !own).map(|program| {
            let folder = restored.clone().unwrap_or_else(|| self.folder.read(cx).path().to_path_buf());
            mcp::server_command(&program, &folder, &self.id, role, asks, self.app_socket.as_deref())
        });
        // The scratch pad is the thread's own, outside the repository.
        let scratch = self.store.scratch_dir(&self.cwd, &self.id);
        let _ = std::fs::create_dir_all(&scratch);
        self.fresh_session = self.transcript.session_id.is_none();
        // Claude Code and Codex run as the user has them, but for bots.
        let as_it_is = !own && self.bot.is_none();
        let mut options = StartOptions {
            used_up: self.gpt_used_up(cx),
            resume: self.transcript.session_id.clone(),
            model: self.model_choice.clone(),
            models: self.catalog.read(cx).models.get(&agent.kind).cloned().unwrap_or_default(),
            effort: self.effort_choice.clone(),
            permission_mode: Some(permission_mode()),
            mcp_servers: tools.into_iter().collect(),
            app_tools: if own { mcp::catalog(role).into_iter().chain(user.tools).collect() } else { Vec::new() },
            allowed_tools: mcp::tool_names(role)
                .iter()
                .map(|tool| format!("mcp__{}__{tool}", mcp::SERVER_NAME))
                .chain(asks.then(|| ar_agents::ASK_USER.to_owned()))
                .collect(),
            system_prompt: added_prompt(agent.kind, bot_prompt.as_deref(), || {
                let folder = self.folder.read(cx);
                let path = restored.as_deref().unwrap_or(launch_in);
                // The git connector may not have read a newly opened or initialized repo yet.
                let info = (!ar_store::settings::is_no_repo(&self.cwd)
                    && (folder.info.root.is_none() || folder.path() != path))
                    .then(|| ar_repo::files::WorkspaceInfo::of(path));
                let mut context = mcp::session_prompt(info.as_ref().unwrap_or(&folder.info), &scratch, role);
                // A conversation from before may still call the tools by their old names, which the
                // agent can refuse without asking the app. A bot's prompt says so itself.
                if !self.fresh_session && bot_prompt.is_none() {
                    let _ = write!(context, "\n\n{}", ar_store::bots::RENAMED_TOOLS);
                }
                let _ = write!(context, "\n\n{}", mcp::SEARCH_GUIDANCE);
                if !user.servers.is_empty() {
                    let names = user.servers.join(", ");
                    let _ = write!(context, " The user's MCP servers ({names}) have tools too, found the same way.");
                }
                context
            }),
            bot: bot_prompt.filter(|_| own).map(|prompt| self.bot_session(prompt)),
            // A bot keeps its memory in its home, without asking each time.
            // The bot's own session, and no other (never a worker's or a chat's), gets the bot's key
            // and the shim on its PATH, to call the app from its shell (`agent-hub call`).
            env: crate::bot_keys::session_env(self.bot.as_ref().map(|bot| bot.id.as_str()), self.app_socket.as_deref()),
            data_dir: own.then(|| ar_store::settings::data_dir().join("pi")),
            extra_dirs: std::iter::once(scratch).chain(self.bot.as_ref().map(|bot| bot.store.home(&bot.id))).collect(),
            resume_at: self.resume_at.take(),
            context,
            read_only: self.planner,
            ..StartOptions::default()
        };
        let Some(adapter) = agents::adapter(agent.kind) else {
            let changed = self.push_error(format!("Agent Hub can't run {} yet", agent.kind.name()));
            self.changed(changed, cx);
            return false;
        };
        // Every MCP server of the user's that's on, as they are now, behind the app's
        // gateway: a change reaches a thread at its next session. Beside them, those
        // the agent has itself.
        if !own {
            let names = as_it_is.then(|| crate::mcp::own_names(adapter, launch_in));
            crate::mcp::for_thread(&mut options, &crate::data::hub(cx), &self.owner(cx), names.as_deref());
        }
        let sdk = if agent.kind == AgentKind::Claude { crate::claude_sdk::installed() } else { None };
        self.just_started = (!own).then(|| (options.resume_at.clone(), std::time::SystemTime::now()));
        match agents::launch(&agent, launch_in, &options, sdk) {
            Ok(session) => {
                // What the user always allows in the repo is answered without asking.
                session.follow_policy(self.policy.clone());
                let events = session.events();
                self.delivery.set_steering(session.steering());
                self.delivery.set_one_turn(session.ends_with_turn());
                self.session = Some(session);
                self.session_mode = options.permission_mode;
                self.listening += 1;
                let listening = self.listening;
                self.events_task = Some(cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        // A session the thread ended while following one of its events may
                        // have said more already: none of that is the thread's any more.
                        let heard = this.update(cx, |this, cx| {
                            let heard = this.listening == listening;
                            if heard {
                                this.on_event(event, cx);
                            }
                            heard
                        });
                        if !matches!(heard, Ok(true)) {
                            break;
                        }
                    }
                }));
                true
            }
            Err(err) => {
                let changed = self.push_error(format!("{err:#}"));
                self.changed(changed, cx);
                cx.emit(ThreadEvent::Failed { error: format!("{err:#}") });
                false
            }
        }
    }

    /// Has the folder the agent works in ready before its session starts: a new
    /// thread's worktree made, and recorded with the thread at once. An error
    /// rather than the main checkout when there's none.
    fn ready_own_folder(&mut self, message: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if self.in_worktree && self.transcript.session_id.is_none() {
            // A thread that's handed over has its title to be named from, not the handoff.
            let title = self.title.as_deref().filter(|_| message.starts_with(ar_agents::handoff::CONTINUATION));
            let folder = ar_repo::worktree::create(&self.cwd, &worktree_name(&self.id, title.unwrap_or(message)))
                .map_err(|err| format!("Couldn't make a worktree for the thread: {err:#}"))?;
            tracing::info!(thread = %self.id, folder = %folder.display(), "Made the thread's worktree");
            self.in_worktree = false;
            self.follow_folder(&folder, cx);
            self.session_folder = Some(folder);
            cx.emit(SaveThread);
        }
        match &self.session_folder {
            Some(folder) if !folder.is_dir() => {
                Err(format!("The folder this thread works in is gone: {}", folder.display()))
            }
            _ => Ok(()),
        }
    }

    /// Gets the turn of Agent Hub's own agent the token it asked for, refreshed
    /// off the UI thread, one refresh at a time whoever asks.
    fn give_token(&mut self, refused: Option<i64>, cx: &mut Context<Self>) {
        let Some(program) = self.agents.get(self.active).map(|agent| agent.path.clone()) else { return };
        let listening = self.listening;
        let token = cx.background_spawn(async move { crate::chatgpt::ACCOUNT.fresh(&program, refused) });
        cx.spawn(async move |this, cx| {
            let token = token.await;
            let _ = this.update(cx, |this, _| {
                // Only the session that asked.
                if this.listening == listening
                    && let Some(session) = &this.session
                    && let Err(err) = session.give_token(token.as_ref().map_err(String::as_str))
                {
                    tracing::info!(thread = %this.id, "Could not give the agent its token: {err:#}");
                }
            });
        })
        .detach();
    }

    /// Runs a tool the app runs for its own agent, on a thread of its own: one
    /// of the app's as the tool server would (it asks the app, whose answers
    /// come from this thread), or one of the user's MCP servers' over the
    /// thread's connection to it.
    fn run_app_tool(&mut self, call: AppToolCall, cx: &mut Context<Self>) {
        let AppToolCall { id, name, input } = call;
        let cancel = CallGuard::default();
        let stopped = cancel.0.clone();
        self.app_calls.insert(id.clone(), cancel);
        // Only Agent Hub's own agent's `bash` asks for these: they're no tools of the others'.
        if name == ar_agents::RUN_COMMAND && self.agent_kind() == Some(AgentKind::Hub) {
            return self.run_command(&id, &input, cx);
        }
        if name == ar_agents::BACKGROUND_COMMAND && self.agent_kind() == Some(AgentKind::Hub) {
            let done = self.run_in_background(&input, cx);
            let is_error = done.is_err();
            let text = done.unwrap_or_else(|why| why);
            return self.tell_app_call(&id, AppCall::Done(vec![ToolContent::Text(text)], is_error));
        }
        let (said, heard) = async_channel::unbounded();
        let folder = self.folder.read(cx).path().to_path_buf();
        let run: Box<dyn FnOnce() + Send> = if let Some((server, tool)) = self.server_tools.get(&name).cloned() {
            let pool = crate::mcp::pool(&crate::data::hub(cx));
            let (thread, owner) = (self.id.clone(), self.owner(cx));
            Box::new(move || {
                let caller = Caller { thread: &thread, folder: &folder, owner: &owner };
                let mut progress = |text| drop(said.send_blocking(AppCall::Progress(text)));
                let follow = Follow { cancel: &stopped, progress: &mut progress };
                let (content, is_error) = match pool.call_for(caller, &server, &tool, &input, follow) {
                    Ok(answered) => crate::mcp::answered(&server, answered),
                    Err(why) => (vec![ToolContent::Text(why)], true),
                };
                let _ = said.send_blocking(AppCall::Done(content, is_error));
            })
        } else {
            let app = self.app_requests.clone().map(ipc::App::Itself);
            let host = mcp::AppHost { app, thread: self.id.clone(), key: None };
            let role = self.tool_role;
            Box::new(move || {
                let tool = mcp::tool_of(&name).unwrap_or(&name);
                let done = mcp::call(host, folder, role, tool, &input);
                let _ = said.send_blocking(AppCall::Done(vec![ToolContent::Text(done.text)], done.is_error));
            })
        };
        if let Err(err) = std::thread::Builder::new().name("app-tool".into()).spawn(run) {
            tracing::error!("Could not start a thread for a tool call: {err}");
        }
        cx.spawn(async move |this, cx| {
            loop {
                let next = heard.recv().await.unwrap_or_else(|_| {
                    AppCall::Done(vec![ToolContent::Text("Agent Hub couldn't run the tool".into())], true)
                });
                let done = matches!(next, AppCall::Done(..));
                let told = this.update(cx, |this, _| this.tell_app_call(&id, next));
                if done || told.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Passes on to the session how the call `id` is going, unless it was given up on.
    fn tell_app_call(&mut self, id: &str, said: AppCall) {
        // A stop, or the session's end, may have come first.
        let waited = match said {
            AppCall::Progress(_) => self.app_calls.contains_key(id),
            AppCall::Done(..) => self.app_calls.remove(id).is_some(),
        };
        let Some(session) = self.session.as_ref().filter(|_| waited) else { return };
        let told = match said {
            AppCall::Progress(text) => session.app_tool_progress(id, &text),
            AppCall::Done(content, is_error) => session.answer_app_tool(id, &content, is_error),
        };
        if let Err(err) = told {
            tracing::warn!(thread = %self.id, "Could not answer the agent's tool call: {err:#}");
        }
    }

    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        // What the agent's API answered says its sign-in is good: the next waiting for it may go.
        if (event.from_model() || matches!(event, Event::Exited { .. }))
            && let Some(kind) = self.awaiting_api.take()
        {
            crate::sign_in::reached_api(kind, cx);
        }
        if let Event::Started { model: Some(model), .. } = &event {
            self.running_plan = self.agent_kind().and_then(|kind| kind.plan(Some(model)));
        }
        // The agent answers about its context once it's ready, and after each turn.
        if self.starts_over(&event, cx) {
            return;
        }
        if let Event::WorkspaceChanged { folder } = &event {
            cx.emit(MoveWorkspace(folder.clone()));
        }
        // A session started in a worktree, or resumed in one, works there.
        if let Event::Started { folder: Some(folder), .. } = &event {
            self.follow_folder(folder, cx);
        }
        if let Event::PassingError { why, .. } = &event {
            self.passing = Some(*why);
        }
        if let Event::PermissionMode(mode) = event {
            self.session_mode = Some(mode);
        }
        match event {
            Event::BackgroundWork { running } => self.background_work = running,
            // What ran in the background ended with the agent's process.
            Event::Exited { .. } => self.background_work = 0,
            _ => {}
        }
        if self.background_work == 0 && matches!(event, Event::TurnFinished { .. } | Event::Exited { .. }) {
            self.background_for = None;
        }
        // What the agent says about its usage goes to the app's book; a limit that refuses the turn pauses it.
        if let Event::Usage(update) = &event {
            if update.is_limited() && self.transcript.busy {
                self.limit_hit = Some(LimitHit { until: update.limited_until });
                self.limit_usage = Some(update.clone());
            }
            if let (Some(book), Some(plan)) = (UsageBook::global(cx), self.running_plan) {
                let update = update.clone();
                book.update(cx, |book, cx| book.record(plan, update, cx));
            }
        }
        // Charged past the plan's limits: the turn's end pauses the thread, and no other starts on that plan.
        if let Event::CreditsCharged { until } = &event {
            let until = until.filter(|until| *until > now()).unwrap_or_else(|| now() + CREDITS_HOLD);
            if let (Some(book), Some(plan)) = (UsageBook::global(cx), self.running_plan) {
                book.update(cx, |book, cx| book.hold(plan, until, cx));
            }
            self.limit_hit = Some(LimitHit { until: Some(until) });
        }
        if let Event::WorkUsage(usage) = event
            && self.routing_turn.is_some()
        {
            self.work_usage.add(usage);
        }
        // Agent Hub's own agent runs a turn on one model, which it says once the turn has begun.
        if let Event::Started { model: Some(model), .. } = &event
            && self.routing_turn.is_some()
            && self.agent_kind() == Some(AgentKind::Hub)
        {
            self.models_used = vec![model.clone()];
        }
        if let Event::ModelsUsed(models) = &event
            && self.routing_turn.is_some()
        {
            self.models_used.clone_from(models);
        }
        if let Event::ContextEntry(entry) = event {
            // It belongs to what the chat shows last; saved at once, as the next turn starts from it.
            self.unsaved_entries.push(StoredEntry { item: self.transcript.len().saturating_sub(1), entry });
            cx.emit(SaveThread);
            return;
        }
        // Its card is the tool call's own; the app runs the tool and answers.
        let event = match event {
            Event::AppToolCall(call) => return self.run_app_tool(call, cx),
            Event::TokenNeeded { refused } => return self.give_token(refused, cx),
            Event::Handoff { text } => return self.hand_over_in_place(text),
            Event::AppToolCancelled { id } => {
                self.app_calls.remove(&id);
                self.commands.cancel(&id);
                return;
            }
            event => event,
        };
        if matches!(event, Event::TurnFinished { .. }) {
            Self::refresh_usage(self.running_plan, cx);
        }
        if self.handoff.is_some() {
            self.on_handoff_event(event, cx);
            return;
        }
        let refused = match &event {
            Event::TurnFinished { error: Some(_) } if !self.stopping => self.limit_hit.take(),
            Event::TurnFinished { .. } | Event::Exited { .. } => {
                self.limit_hit = None;
                None
            }
            _ => None,
        };
        // A turn that failed on a passing error is tried again by itself, while tries are left.
        let ended = matches!(event, Event::TurnFinished { .. } | Event::Exited { .. });
        let told = if ended { self.passing.take() } else { None };
        let failed = match &event {
            Event::TurnFinished { error: Some(error) } => Some(error.as_str()),
            Event::Exited { error: Some(error) } if self.transcript.busy || self.retry.is_some() => {
                Some(error.as_str())
            }
            _ => None,
        };
        let why = failed.filter(|_| refused.is_none() && !self.stopping).and_then(|error| {
            let sign_in = || self.plan_adapter().is_some_and(|adapter| adapter.transient_error(error));
            told.or_else(|| sign_in().then_some(PassingError::SignIn))
        });
        let transient = why.is_some();
        if let Some(why) = why
            && std::mem::replace(&mut self.retry_why, why) != why
        {
            // Each kind has its own tries.
            self.retry_attempts = 0;
        }
        // The process's own exit, after the turn's error that is already waiting on its retry.
        let swallow_exit = transient && matches!(event, Event::Exited { .. }) && self.retry.is_some();
        let retry_in = why
            .filter(|_| !swallow_exit)
            .and_then(|why| retry_delay(why, self.retry_attempts.saturating_add(1), &self.id));
        self.time_answer(&event, retry_in.is_some() || swallow_exit);
        if matches!(event, Event::TurnFinished { .. } | Event::Exited { .. }) {
            self.finish_routing_turn(refused.is_some(), cx);
        }
        // A model picked meanwhile on another plan has nothing to wait for: the turn just fails.
        let limited = refused.filter(|_| self.usage_plan() == self.running_plan);
        let finished = matches!(event, Event::TurnFinished { error: None }) && !self.stopping;
        if matches!(event, Event::Exited { .. }) {
            self.rollover_check = None;
        }
        if finished
            && self.bot.is_some()
            && self.session.is_some()
            && !self.handoff_put_off
            && self.background_work == 0
        {
            // Context may arrive after TurnFinished. Hold the queue before Delivery can
            // start the next turn, so a due handoff goes ahead of what was waiting.
            self.delivery.reserve();
            self.rollover_check = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(ROLLOVER_CHECK_WAIT).await;
                let _ = this.update(cx, Self::check_rollover);
            }));
        }
        if matches!(event, Event::TurnFinished { .. }) {
            self.quiet_end = false;
            // The user stopped it: they aren't waiting for the answer.
            if self.stopping {
                self.answer_owed = false;
            }
        }
        let mut answered_elsewhere = false;
        let settled_review = if matches!(event, Event::TurnFinished { .. } | Event::Exited { .. }) {
            let baseline = self.review_comment_baseline.take();
            let addressed = if finished { self.end_addressed() } else { None };
            self.answering = None;
            let review = self.transcript.answering_review();
            let posted = finished
                && baseline
                    .zip(review.and_then(|id| self.own_review_comments(id)))
                    .is_some_and(|(before, after)| after > before);
            let start = self.transcript.settle_review_turn(posted, finished);
            if finished && let Some(start) = start {
                self.quiet_end = ar_agents::transcript::ends_silently(&self.transcript.items[start..]);
            }
            answered_elsewhere = addressed.is_some();
            addressed.or(start)
        } else {
            None
        };
        if finished {
            self.turn_ending = self.transcript.turn_ending();
        }
        if finished && self.bot.is_some() {
            // Where the turn began: what it did by itself, or its message.
            let start = self.transcript.turn_start().unwrap_or_else(|| {
                let message = |item: &Item| matches!(item, Item::User { .. } | Item::FreshSession { .. });
                self.transcript.items.iter().rposition(message).map_or(0, |at| at + 1)
            });
            // What the chat is owed is as it was before a turn that answered somewhere else.
            if !answered_elsewhere {
                self.end_bot_turn(start);
            }
            self.ask_for_inbox_answers();
        }
        let steps = self.delivery.observe(&event);
        if matches!(event, Event::TurnFinished { .. }) {
            self.end_with_turn(cx);
        }
        let thread_event = match &event {
            Event::TurnFinished { .. } if self.stopping => Some(ThreadEvent::Interrupted),
            _ if retry_in.is_some() || swallow_exit => None,
            Event::TurnFinished { error: Some(_) } if limited.is_some() => None,
            Event::TurnFinished { error: Some(error) } => Some(ThreadEvent::Failed { error: error.clone() }),
            Event::Exited { .. } if self.transcript.busy => Some(ThreadEvent::Interrupted),
            _ => None,
        };
        // Once for a session: the agent says it started at each of its turns.
        let started_fresh = matches!(event, Event::Started { .. }) && std::mem::take(&mut self.fresh_session);
        let settled = matches!(event, Event::ContextUsage(_));
        // The agent's process ended; the next message resumes its session.
        let exited = matches!(event, Event::Exited { .. });
        let ready = matches!(event, Event::Models(_) | Event::TurnFinished { .. });
        // Saved as it goes: a crash loses at most what the agent is writing.
        let save = matches!(
            event,
            Event::Started { .. }
                | Event::TurnFinished { .. }
                | Event::Exited { .. }
                | Event::ToolCall { .. }
                | Event::ToolResult { .. }
                | Event::PermissionRequest(_)
                | Event::Plan(_)
                | Event::BackgroundWork { .. }
        );
        // What the agent writes is saved as it comes, a moment at a time.
        let streamed = writes(&event);
        let dropped = matches!(event, Event::Dropped);
        let only_words = more_words(&event);
        // A turn its agent started by itself (as when its background work ended)
        // is saved as running at once, as one a message starts is.
        let was_busy = self.transcript.busy;
        let marked = if event.is_work() && !was_busy { self.go_on_addressed() } else { None };
        // A turn the user stopped ends with its own notice and Retry; others cut short can go on.
        let stopped = self.stopping;
        if matches!(event, Event::TurnFinished { .. }) {
            self.turn_stopped = stopped;
        }
        // The usage limit's error shows once: refused again, the turn ends without another.
        let event = match event {
            Event::TurnFinished { error: Some(_) } if limited.is_some() && self.limit_shown => {
                Event::TurnFinished { error: None }
            }
            event => event,
        };
        let changed = match event {
            Event::Exited { .. } if swallow_exit => None,
            Event::TurnFinished { .. } | Event::Exited { .. } if std::mem::take(&mut self.stopping) => {
                Some(match self.stop_note.take() {
                    Some(note) => self.transcript.stopped_with(note),
                    None => self.transcript.stopped(),
                })
            }
            event => self.transcript.apply(event),
        };
        if was_busy && !self.transcript.busy {
            self.moved = now();
        }
        if dropped && let Some(from) = changed {
            self.drop_saved(from);
        }
        // The error of a try that failed again isn't shown twice.
        let changed = if retry_in.is_some() {
            if std::mem::replace(&mut self.retry_shown, true)
                && matches!(self.transcript.items.last(), Some(Item::Error { .. }))
            {
                self.transcript.items.pop();
            }
            changed.map(|at| at.min(self.transcript.items.len()))
        } else {
            changed
        };
        let changed = match limited {
            Some(_) => {
                self.limit_shown = true;
                // Refused at once, it didn't go on: the line saying so goes.
                [changed, self.take_back_going_on()].into_iter().flatten().min()
            }
            None if finished => {
                self.limit_shown = false;
                changed
            }
            None => changed,
        };
        // What the agent is doing comes after the items, and changes with every event.
        let changed =
            changed.into_iter().chain(settled_review).chain(marked).min().unwrap_or(self.transcript.items.len());
        if only_words && was_busy {
            self.wrote(changed, cx);
        } else {
            self.changed(changed, cx);
        }
        if ready && let Some(session) = &self.session {
            let _ = session.request_context_usage();
        }
        let went_on = !was_busy && self.transcript.busy;
        if went_on {
            match self.pause.as_ref().and_then(|pause| pause.by.clone()) {
                // Someone paused it: a turn it starts by itself (its background work ended) stops too.
                Some(by) => {
                    self.stop_by(&by, cx);
                }
                // Working again, by itself: no usage limit holds it.
                None => self.end_pause(cx),
            }
        }
        if save || went_on {
            self.stream_save = None;
            cx.emit(SaveThread);
        } else if streamed {
            self.save_soon(cx);
        }
        if exited {
            self.session = None;
            self.commands.end();
        }
        if matches!(thread_event, Some(ThreadEvent::Interrupted)) && !stopped {
            self.interrupted = true;
        }
        self.add_hint();
        if started_fresh && let Some(bot) = &self.bot {
            bot.set_session_started(Some(now()));
        }
        if finished {
            // A worktree turn can commit on its own branch or merge into the base checkout.
            if self.folder.read(cx).info.worktree_of.is_some() {
                self.folder.update(cx, Folder::refresh);
            }
            // As the data has it now: the views may not have heard of a command's start or end.
            let awaits = crate::data::database().read(|read| processes::awaited(read, &self.id));
            self.awaits_command = awaits.unwrap_or(self.awaits_command);
            let more_waiting = self.delivery.is_busy()
                || (self.rollover_check.is_some()
                    && (self.delivery.has_ready_notices()
                        || self.delivery.pending().any(|message| {
                            message.pauses.is_empty() || render_pause_notices(message.clone()).is_some()
                        })));
            cx.emit(ThreadEvent::TurnEnded {
                last_reply: self.last_reply(),
                more_waiting,
                background: self.background_work > 0
                    || self.awaits_command
                    || self.transcript.posted().next().is_some(),
            });
            self.name_after_first_turn(cx);
        }
        if let Some(thread_event) = thread_event {
            cx.emit(thread_event);
        }
        if let Some(LimitHit { until }) = limited {
            self.pause_for_limit(until, was_busy, cx);
            // Those watching hear of the pause once, not each time going on is refused again.
            if self.auto_resumes == 0
                && let Some(pause) = self.pause.as_ref().filter(|pause| pause.is_limit())
            {
                cx.emit(ThreadEvent::Paused { since: pause.since });
            }
        } else if finished {
            self.auto_resumes = 0;
        }
        if finished {
            self.retry_attempts = 0;
            self.retry_shown = false;
        } else if transient && retry_in.is_none() && !swallow_exit {
            // Out of tries: it fails as it would have, and a later message gets fresh ones.
            self.retry_attempts = 0;
            self.retry_shown = false;
        }
        // Words change nothing of the queue: no save of it, and no redraw for it.
        if !(only_words && steps.is_empty()) {
            self.run(steps, cx);
        }
        if let Some(delay) = retry_in {
            self.begin_retry(delay, cx);
        }
        if settled {
            self.check_rollover(cx);
        }
    }

    /// Lets go of the session if it's over with its turn
    /// ([`Session::ends_with_turn`]): the process finishes in the background,
    /// and is stopped with whatever it left running. Its exit isn't news, and
    /// nothing it still says is the thread's: the next turn is another session's.
    fn end_with_turn(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.take_if(|session| session.ends_with_turn()) else { return };
        self.stop_listening();
        self.background_work = 0;
        cx.background_spawn(async move { session.shutdown(SHUTDOWN_GRACE) }).detach();
    }

    /// Waits `delay` and then tries again, after a turn failed on a passing error.
    fn begin_retry(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let attempt = self.retry_attempts.saturating_add(1);
        let at = now() + i64::try_from(delay.as_secs()).unwrap_or(i64::MAX / 2);
        let why = self.retry_why;
        tracing::info!(thread = %self.id, attempt, ?delay, ?why, "A turn failed on a passing error; trying again");
        self.retry = Some(Retry { attempt, at, why });
        let steps = self.delivery.stopped();
        self.run(steps, cx);
        self.arm_retry(cx);
        cx.emit(SaveThread);
        cx.notify();
    }

    /// Looks at the retry's time again within [`LIMIT_TICK`]: the timer's clock stops while the machine sleeps.
    fn arm_retry(&mut self, cx: &mut Context<Self>) {
        let Some(retry) = self.retry else { return };
        let wait = u64::try_from((retry.at - now()).clamp(1, LIMIT_TICK)).unwrap_or(1);
        self.retry_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(wait)).await;
            let _ = this.update(cx, Self::check_retry);
        }));
    }

    fn check_retry(&mut self, cx: &mut Context<Self>) {
        match self.retry {
            Some(retry) if now() >= retry.at => self.retry_now(cx),
            Some(_) => self.arm_retry(cx),
            None => {}
        }
    }

    /// Forgets the retry, without sending anything.
    fn end_retry(&mut self) {
        self.retry = None;
        self.retry_timer = None;
    }

    /// Tries again now rather than at the retry's time: the turn as [`Again`] has it, or after a
    /// sign-in error the agent is told, in its session, to go on where it left off.
    pub fn retry_now(&mut self, cx: &mut Context<Self>) {
        let Some(retry) = self.retry else { return };
        self.end_retry();
        self.retry_attempts = retry.attempt;
        tracing::info!(thread = %self.id, attempt = retry.attempt, "Trying again");
        if retry.why != PassingError::SignIn {
            if let Some(again) = self.again() {
                self.go_again(again, cx);
            }
            cx.emit(SaveThread);
            cx.notify();
            return;
        }
        let steps = self.delivery.deliver_alone(Queued {
            id: message_id(),
            text: RETRY_MESSAGE.to_owned(),
            attachments: Vec::new(),
            images: Vec::new(),
            origin: self.goes_on_as(),
            cards: Vec::new(),
            pauses: Vec::new(),
        });
        cx.emit(SaveThread);
        self.run(steps, cx);
        cx.notify();
    }

    /// Gives up the retry, for the user: what waits stays held for them.
    pub fn stop_retry(&mut self, cx: &mut Context<Self>) {
        self.give_up_retry(None, cx);
    }

    /// Gives up the retry, which ends the turn as stopping it does, with a line saying `note`, or
    /// "Stopped". A failed sign-in isn't the turn's to stop: the thread stays failed on it.
    fn give_up_retry(&mut self, note: Option<String>, cx: &mut Context<Self>) {
        if let Some(retry) = self.retry {
            self.end_retry();
            self.retry_attempts = 0;
            self.retry_shown = false;
            self.turn_stopped = true;
            if retry.why != PassingError::SignIn {
                self.answer_owed = false;
                let changed = self.transcript.stopped_with(note.unwrap_or_else(|| "Stopped".to_owned()));
                self.changed(changed, cx);
                cx.emit(ThreadEvent::Interrupted);
            }
            cx.emit(SaveThread);
            cx.notify();
        }
    }

    /// When the thread tries again, and which try it is, while it waits to.
    pub fn retry_pending(&self) -> Option<Retry> {
        self.retry
    }

    fn check_rollover(&mut self, cx: &mut Context<Self>) {
        let waiting_for_context = self.rollover_check.take().is_some();
        self.hand_over_if_due(cx);
        if waiting_for_context && self.handoff.is_none() {
            let steps = self.delivery.unreserve();
            self.run(steps, cx);
        }
    }

    /// Has a bot hand over to a fresh session between turns, once its context
    /// or age crosses the limit. The handoff runs ahead of waiting messages,
    /// unless background work is running or a failed or stopped turn holds the queue.
    fn hand_over_if_due(&mut self, cx: &mut Context<Self>) {
        let (Some(bot), Some(session)) = (&self.bot, &self.session) else {
            return;
        };
        // Agent Hub's own agent compacts its conversation in place instead ([`Self::hand_over_in_place`]).
        if self.agent_kind() == Some(AgentKind::Hub) {
            return;
        }
        let quiet = self.handoff.is_none()
            && !self.handoff_put_off
            && !self.transcript.busy
            && !self.stopping
            && !self.is_done()
            && self.pause.is_none()
            && self.background_work == 0
            && self.delivery.is_between_turns();
        let used = self.transcript.context.as_ref().map_or(0, |context| context.used);
        if !quiet || !needs_rollover(used, bot.session_started(), now()) {
            return;
        }
        if let Err(err) = session.send(HANDOFF_REQUEST, &[]) {
            tracing::warn!(bot = %bot.id, "Could not ask the bot to hand over to a fresh session: {err:#}");
            self.handoff_put_off = true;
            return;
        }
        tracing::info!(bot = %bot.id, used, "Bot hands over to a fresh session");
        self.delivery.reserve();
        self.handoff = Some(Handoff { turn: Transcript::default(), stopped: false });
        // The thread shows as working, so what the user sends meanwhile waits.
        self.transcript.busy = true;
        self.changed(self.transcript.items.len(), cx);
    }

    /// Follows the turn in which a bot hands over: none of it joins the
    /// conversation or moves the thread's task. Its last reply is the
    /// handoff, which the fresh session starts with. A turn that fails falls
    /// back to a fresh session from the bot's memory and its last handoff;
    /// one the user stopped, or the usage limit refused, leaves the session
    /// as it was, to hand over after a later turn.
    fn on_handoff_event(&mut self, event: Event, cx: &mut Context<Self>) {
        let Some(handoff) = &mut self.handoff else { return };
        let error = match event {
            // Nobody sees the turn to answer what it asks: it's refused.
            Event::PermissionRequest(request) => {
                tracing::info!(thread = %self.id, tool = %request.tool, "Refused what a bot's handoff asked");
                if let Some(Err(err)) = self.session.as_ref().map(|session| session.answer(&request, false)) {
                    tracing::warn!("Could not refuse what a bot's handoff asked: {err:#}");
                }
                return;
            }
            Event::TurnFinished { error } => error,
            Event::Exited { error } => {
                self.session = None;
                Some(error.unwrap_or_else(|| "The agent has stopped.".to_owned()))
            }
            event => {
                handoff.turn.apply(event);
                return;
            }
        };
        let Some(handoff) = self.handoff.take() else { return };
        let limited = self.limit_hit.take().is_some();
        self.transcript.busy = false;
        if handoff.stopped || limited {
            tracing::info!(thread = %self.id, limited, "Put off the bot's handoff to a fresh session");
            self.handoff_put_off = true;
            if self.session.is_none() {
                self.delivery.ended();
            }
            let steps = self.delivery.unreserve();
            self.changed(self.transcript.items.len(), cx);
            self.run(steps, cx);
            return;
        }
        let written = handoff.turn.last_reply().map(|reply| reply.trim().to_owned());
        match (&error, &written) {
            (None, Some(_)) => {}
            (Some(error), _) => tracing::warn!(thread = %self.id, "The bot's handoff failed: {error}"),
            (None, None) => tracing::warn!(thread = %self.id, "The bot wrote no handoff"),
        }
        self.start_fresh(written.filter(|_| error.is_none()), cx);
    }

    /// Stops following the session's events, before the thread ends it itself.
    fn stop_listening(&mut self) {
        self.rollover_check = None;
        self.events_task = None;
        self.listening += 1;
        self.app_calls.clear();
        self.commands.end();
    }

    /// Saves the thread after [`STREAM_SAVE`], unless a save is already on its way.
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        if self.stream_save.is_some() {
            return;
        }
        self.stream_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STREAM_SAVE).await;
            let _ = this.update(cx, |this, cx| {
                this.stream_save = None;
                cx.emit(SaveThread);
            });
        }));
    }

    /// Ends a bot's session for a fresh one, marked in the conversation. The
    /// fresh session starts at once with `handoff`, what the bot wrote for it,
    /// as its first message, ahead of what waited meanwhile. Without one (the
    /// bot couldn't write it) it starts with the next message, from the bot's
    /// memory and its last handoff.
    fn start_fresh(&mut self, handoff: Option<String>, cx: &mut Context<Self>) {
        let mut name = String::new();
        if let Some(bot) = &self.bot {
            name = bot.store.get(&bot.id).map_or_default(|bot| bot.name);
            if let Some(handoff) = &handoff
                && let Err(err) = bot.store.set_checkpoint(&bot.id, handoff)
            {
                tracing::error!("Could not save the bot {}'s handoff: {err}", bot.id);
            }
            bot.set_session_started(None);
            tracing::info!(bot = %bot.id, handed_over = handoff.is_some(), "Bot session gave way to a fresh one");
        }
        // The old session's exit isn't news: stop listening before ending it.
        self.stop_listening();
        self.session = None;
        self.delivery.ended();
        self.transcript.busy = false;
        self.transcript.session_id = None;
        // The fresh session's conversation can't go back into the old one's.
        self.transcript.checkpoint = None;
        self.transcript.context = None;
        let at = self.transcript.items.len();
        self.transcript.items.push(Item::FreshSession {
            bot: name,
            handoff: handoff.clone(),
            at: Some(now()),
            continued: None,
        });
        self.changed(at, cx);
        cx.emit(SaveThread);
        if let Some(handoff) = handoff {
            self.delivery.wait_first(Queued {
                id: message_id(),
                text: handoff_prompt(&handoff),
                attachments: Vec::new(),
                images: Vec::new(),
                origin: Origin::Handoff,
                cards: Vec::new(),
                pauses: Vec::new(),
            });
        }
        let steps = self.delivery.unreserve();
        self.run(steps, cx);
    }

    /// Tells the agent, before its next turn and out of the transcript's
    /// sight, what `text` says: as when a chat becomes a bot, it's the bot's
    /// handover. The same hidden first message a fresh session starts from.
    pub fn hand_over(&mut self, text: String, cx: &mut Context<Self>) {
        self.delivery.wait_first(Queued {
            id: message_id(),
            text,
            attachments: Vec::new(),
            images: Vec::new(),
            origin: Origin::Handoff,
            cards: Vec::new(),
            pauses: Vec::new(),
        });
        let steps = self.delivery.unreserve();
        self.run(steps, cx);
    }

    /// The models of `kind` the catalog knows, and the effort it starts with: what the
    /// message box's picker offers for an agent the thread may go on with.
    pub fn catalog_of(&self, kind: AgentKind, cx: &App) -> (Vec<ModelOption>, Option<String>) {
        let catalog = self.catalog.read(cx);
        (catalog.models.get(&kind).cloned().unwrap_or_default(), catalog.effort.get(&kind).cloned())
    }

    /// The model of `kind` named `choice` (its id, the model it runs, or its
    /// name), or without one the model `kind` starts with; `None` when the
    /// agent's models aren't known. Refused when `kind` has no such model.
    pub fn model_of(&self, kind: AgentKind, choice: Option<&str>, cx: &App) -> Result<Option<ModelOption>, String> {
        let catalog = self.catalog.read(cx);
        let mut models = catalog.models.get(&kind).cloned().unwrap_or_default();
        // The thread's own agent may have said its models only in this session.
        if models.is_empty() && self.agent_kind() == Some(kind) {
            models.clone_from(&self.transcript.models);
        }
        let named = |name: &str| {
            let found = models.iter().find(|option| {
                option.id == name || option.model.as_deref() == Some(name) || option.name.eq_ignore_ascii_case(name)
            });
            found.cloned()
        };
        if let Some(choice) = choice {
            return match named(choice) {
                Some(option) => Ok(Some(option)),
                None if models.is_empty() => Ok(None),
                None => {
                    let ids: Vec<&str> = models.iter().map(|option| option.id.as_str()).collect();
                    Err(format!("{} has no model {choice}: use one of {}", kind.name(), ids.join(", ")))
                }
            };
        }
        Ok(catalog.model.get(&kind).and_then(|default| named(default)))
    }

    /// Carries the thread on with another agent or model, in place: the
    /// conversation stays, marked where it changed hands, and the new agent
    /// starts a session of its own in the folder the thread works in, with a
    /// first message the conversation doesn't show ([`continuation_prompt`]):
    /// what the thread is for (`task`, what its ticket asks, if it works on
    /// one), the conversation so far, the plan and the folder's state. The
    /// old session is ended and its usage limit's pause forgotten, so it
    /// never goes on by itself beside the new one. What waited goes after
    /// the handoff. Returns the mark; refused, changing nothing, during a
    /// turn, before the thread's first message, while someone's pause holds
    /// it ([`Self::pause_for`]), or for an agent or model that isn't there.
    /// `ticket_model` is the model it goes on with when `to` names none: the
    /// agent's setup for its ticket's work ([`agents::ticket_model`]), if it
    /// works on one.
    pub fn continue_with(
        &mut self,
        to: &ContinueWith,
        task: Option<&str>,
        ticket_model: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<Continued, String> {
        if self.transcript.is_empty() {
            return Err("The thread hasn't started yet: pick its model in the message box".into());
        }
        if self.is_done() {
            return Err("The thread is done: send it a message to reopen it first".into());
        }
        if self.transcript.busy {
            return Err("The thread is in a turn: stop it, or wait for the turn to end".into());
        }
        // What waited for the sign-in goes back to the queue, to go with the agent that goes on.
        self.drop_gated();
        // Someone's pause holds it until it's resumed: another agent doesn't go on in its place.
        if let Some(pause) = self.pause.as_ref().filter(|pause| !pause.is_limit()) {
            return Err(format!(
                "The thread is paused ({}): resume it first (task_resume, or Resume in the thread)",
                pause.label_for_agents()
            ));
        }
        let name = to.agent.name();
        let Some(index) = self.agents.iter().position(|agent| agent.kind == to.agent && !agent.is_missing()) else {
            return Err(format!("{name} isn't one of your agents"));
        };
        if agents::adapter(to.agent).is_none() {
            return Err(format!("Agent Hub can't run {name} yet"));
        }
        // Without a model named, its ticket's or the default one.
        let own = || agents::set_default(self.catalog.read(cx).models_of(to.agent));
        let unnamed = ticket_model.or_else(|| (to.agent == AgentKind::Hub).then(own).flatten());
        let model = match (&to.model, &unnamed) {
            (None, Some(unnamed)) => self.model_of(to.agent, Some(unnamed), cx).ok().flatten(),
            (named, _) => self.model_of(to.agent, named.as_deref(), cx)?,
        };
        if let (Some(effort), Some(model)) = (&to.effort, &model)
            && !model.efforts.is_empty()
            && !model.efforts.contains(effort)
        {
            return Err(format!("{} takes the efforts {}, not {effort}", model.name, model.efforts.join(", ")));
        }
        // Who worked on it until now: the agent, with its model when the agent stays.
        let previous = self.agent_kind();
        let from = match previous {
            Some(kind) if kind == to.agent => agents::label(kind, self.current_model(cx).as_ref()),
            Some(kind) => kind.name().to_owned(),
            None => "another agent".to_owned(),
        };
        let reason = to.reason.as_deref().map(str::trim).filter(|reason| !reason.is_empty()).map(str::to_owned);
        // One whose agent is gone only moves, whatever had stopped it.
        let gone_agent = previous != Some(to.agent) && self.why_not_offered().is_some();
        let reason = reason.or_else(|| {
            if gone_agent {
                return None;
            }
            let agent = previous.map_or("The agent", AgentKind::name);
            match self.state() {
                ThreadState::Paused => {
                    let plan = self.usage_plan().map_or(agent, Provider::name);
                    Some(format!("{plan} {LIMIT_REACHED}"))
                }
                ThreadState::Failed => Some(format!("{agent}'s turn failed")),
                ThreadState::Interrupted => Some(format!("{agent} was interrupted")),
                _ => None,
            }
        });
        let previous = previous.filter(|kind| *kind != to.agent).map(|agent| PreviousSession {
            agent,
            session_id: self.transcript.session_id.clone(),
            model: self.model_choice.clone().or_else(|| self.reported_model()),
        });
        let mark = Continued { with: agents::label(to.agent, model.as_ref()), from, reason, previous };
        // Another model of an agent whose conversation the app stores takes that up as it is.
        let stays = self.keeps_conversation(to.agent);
        // It's told to go on with a turn that was cut short; else only what waited goes to it.
        let cut_short = matches!(self.state(), ThreadState::Failed | ThreadState::Interrupted)
            || self.pause.as_ref().is_some_and(|pause| pause.interrupted);
        // A worktree the app removed is made again before the handoff says where the work is.
        let restored = (!stays).then(|| self.restore_worktree(cx)).flatten();
        let works_in = restored.clone().unwrap_or_else(|| self.folder.read(cx).path().to_path_buf());
        // One that's gone for good is replaced by a new one, never by the repo's own folder.
        let gone = (!stays && restored.is_none()).then(|| self.gone_folder(cx)).flatten();
        // All of the conversation, so the handoff can tell it from its first message.
        if !stays {
            self.load_all(cx);
        }
        // Answers to questions held over a restart go with the handoff.
        let held: Vec<(usize, Item)> = self
            .transcript
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches!(item, Item::Tool(tool) if matches!(tool.status, ToolStatus::Held(_))))
            .map(|(index, item)| (index, item.clone()))
            .collect();
        let decided = if stays { Vec::new() } else { self.transcript.take_held_decisions() };
        let handoff = (!stays).then(|| {
            let mut handoff = if let Some(gone) = &gone {
                let moved = format!(
                    "The folder this thread worked in, {}, is gone and couldn't be made again: you start in a new \
                     git worktree of the repo, and nothing left uncommitted there is in it.",
                    gone.display()
                );
                self.handoff_with(&mark, task, None, Some(&moved))
            } else if let Some(restored) = &restored {
                // The folder's model hasn't read it yet.
                let info = ar_repo::files::WorkspaceInfo::of(restored);
                let changes = ar_repo::files::changes(&info).unwrap_or_default();
                self.handoff_with(&mark, task, Some(&folder_state(&info, &changes)), None)
            } else {
                self.handoff_for(&mark, task, cx)
            };
            handoff.push_str(&held_note(&decided));
            handoff
        });
        // What it was, to go back to if the new agent can't start.
        let before = Handing {
            pause: self.pause.clone(),
            active: self.active,
            model_choice: self.model_choice.clone(),
            effort_choice: self.effort_choice.clone(),
            in_worktree: self.in_worktree,
            session_folder: self.session_folder.clone(),
            interrupted: self.interrupted,
            restart_message: self.restart_message.clone(),
            limit_shown: self.limit_shown,
            auto_resumes: self.auto_resumes,
            held,
            session: (
                self.transcript.session_id.clone(),
                self.transcript.checkpoint.clone(),
                self.transcript.model.clone(),
                self.transcript.effort.clone(),
            ),
        };
        // The old session ends, asked to finish; its exit isn't news, so stop listening first.
        self.stop_listening();
        if let Some(session) = self.session.take() {
            self.let_end(session, cx);
        }
        (self.sdk, self.first) = (None, None);
        self.delivery.ended();
        // Nothing of it goes on later: not its pause, nor a turn to pick up after a restart.
        self.end_pause(cx);
        self.auto_resumes = 0;
        self.limit_shown = false;
        self.limit_hit = None;
        self.background_work = 0;
        self.stopping = false;
        self.interrupted = false;
        self.forget_restart();
        self.handoff = None;
        self.resume_at = None;
        self.session_mode = None;
        // Questions no call waited on stay open, for the next agent to have the answers.
        let open: Vec<String> = self.transcript.posted().map(|(_, request)| request.id.clone()).collect();
        self.routed.retain(|id| open.contains(id));
        if !stays {
            self.transcript.forget_session();
        }
        // The thread is the new agent's from here, in the folder it works in.
        self.active = index;
        self.model_choice =
            to.model.as_ref().map(|choice| model.as_ref().map_or(choice.clone(), |model| model.id.clone())).or(unnamed);
        self.effort_choice.clone_from(&to.effort);
        self.runs_next = None;
        if !stays {
            self.in_worktree = gone.is_some();
            self.session_folder = Some(works_in).filter(|folder| *folder != self.cwd && gone.is_none());
        }
        if let Some(bot) = &self.bot {
            bot.set_agent(to.agent, self.model_choice.clone(), self.effort_choice.clone());
        }
        tracing::info!(thread = %self.id, with = %mark.with, from = %mark.from, "The thread goes on with another agent");
        let at = self.transcript.items.len();
        self.transcript.items.push(match &handoff {
            Some(handoff) => Item::FreshSession {
                bot: String::new(),
                handoff: Some(handoff.clone()),
                at: Some(now()),
                continued: Some(mark.clone()),
            },
            None => Item::Notice { text: mark.label() },
        });
        self.changed(at, cx);
        cx.emit(SaveThread);
        // The handoff starts the new session at once, ahead of what waited.
        let first = match handoff {
            Some(handoff) => Some((handoff, Origin::Handoff)),
            None => cut_short.then(|| (CARRY_ON_MESSAGE.to_owned(), Origin::App)),
        };
        let first_id = message_id();
        let steps = match first {
            Some((text, origin)) => self.delivery.deliver_first(Queued {
                id: first_id.clone(),
                text,
                attachments: Vec::new(),
                images: Vec::new(),
                origin,
                cards: Vec::new(),
                pauses: Vec::new(),
            }),
            None => self.delivery.release(),
        };
        if !self.run(steps, cx) {
            return Err(self.hand_back(before, &first_id, at, &mark, cx));
        }
        Ok(mark)
    }

    /// The folder of its own the thread worked in, when that's gone.
    fn gone_folder(&self, cx: &App) -> Option<PathBuf> {
        let removed = self.removal.read(cx).get().as_ref().filter(|removal| removal.status == RemovalStatus::Done);
        let folder = self.session_folder.clone().or_else(|| removed.map(|removal| removal.folder.clone()));
        let folder = folder.or_else(|| self.saved_folder.clone())?;
        (!folder.exists() && !ar_store::settings::is_no_repo(&self.cwd)).then_some(folder)
    }

    /// The agent a thread was to go on with couldn't start ([`Self::continue_with`]):
    /// the thread goes back to what it was, with the agent it had, its session (to resume
    /// later) and its pause, waiting again as it did; the line saying it changed hands
    /// goes, and the error stays. What to tell whoever asked.
    fn hand_back(
        &mut self,
        before: Handing,
        handoff: &str,
        mark_at: usize,
        mark: &Continued,
        cx: &mut Context<Self>,
    ) -> String {
        let error = self.transcript.items[mark_at..]
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::Error { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "it didn't start".to_owned());
        tracing::warn!(thread = %self.id, with = %mark.with, "The agent to go on with couldn't start: {error}");
        // The handoff was for the agent that didn't start.
        let _ = self.delivery.take(handoff);
        if matches!(
            self.transcript.items.get(mark_at),
            Some(Item::FreshSession { continued: Some(_), .. } | Item::Notice { .. })
        ) {
            self.transcript.items.remove(mark_at);
        }
        self.active = before.active;
        self.model_choice = before.model_choice;
        self.effort_choice = before.effort_choice;
        self.in_worktree = before.in_worktree;
        self.session_folder = before.session_folder;
        self.interrupted = before.interrupted;
        self.restart_message = before.restart_message;
        self.limit_shown = before.limit_shown;
        // Counted, so a pause doesn't try again for ever.
        self.auto_resumes = before.auto_resumes;
        for (index, item) in before.held {
            if let Some(slot) = self.transcript.items.get_mut(index) {
                *slot = item;
            }
        }
        (self.transcript.session_id, self.transcript.checkpoint, self.transcript.model, self.transcript.effort) =
            before.session;
        if let (Some(bot), Some(kind)) = (&self.bot, self.agent_kind()) {
            bot.set_agent(kind, self.model_choice.clone(), self.effort_choice.clone());
        }
        // What waits stays held (the failed start held it), as while the thread waited.
        self.pause = before.pause;
        self.arm_pause(cx);
        self.changed(mark_at, cx);
        self.save_queue();
        cx.emit(SaveThread);
        format!("{} couldn't start, so the thread stays with {} as it was: {error}", mark.with, mark.from)
    }

    /// The agent's last reply in the conversation.
    fn last_reply(&self) -> Option<String> {
        // A quiet turn said nothing to pass on.
        if self.quiet_end {
            return None;
        }
        self.transcript.last_reply().filter(|reply| !ar_agents::transcript::is_no_reply(reply)).map(str::to_owned)
    }

    /// A test hook for screenshots: adds `item` to the conversation as if the agent made it.
    #[cfg(debug_assertions)]
    pub fn push_test_item(&mut self, item: Item, cx: &mut Context<Self>) {
        self.transcript.items.push(item);
        let changed = self.transcript.items.len() - 1;
        self.changed(changed, cx);
    }

    /// Shows `error` in the thread, such as one the user's message ran into.
    pub fn show_error(&mut self, error: String, cx: &mut Context<Self>) {
        let changed = self.push_error(error);
        self.changed(changed, cx);
    }

    fn push_error(&mut self, error: String) -> usize {
        // Tried again to no avail, it says so once.
        if !matches!(self.transcript.items.last(), Some(Item::Error { text, .. }) if *text == error) {
            self.transcript.items.push(Item::Error { text: error, hint: None, detail: None });
        }
        self.transcript.items.len() - 1
    }

    /// Answers the permission request of the tool call at `index`, as the
    /// operator does in their own threads.
    pub fn answer(&mut self, index: usize, allow: bool, cx: &mut Context<Self>) {
        if !self.operators("answer its request") {
            return;
        }
        self.reply(index, &Reply::Permission(allow), cx);
    }

    /// Answers what the agent asks through the tool call at `index`: its
    /// questions, as the operator does in their own threads.
    pub fn answer_prompt(&mut self, index: usize, answer: &PromptAnswer, cx: &mut Context<Self>) {
        if !self.operators("answer its questions") {
            return;
        }
        self.reply(index, &Reply::Prompt(answer.clone()), cx);
    }

    /// Passes `reply` on to the agent for the request of the tool call at `index`.
    fn reply(&mut self, index: usize, reply: &Reply, cx: &mut Context<Self>) {
        if let Some(request) = self.transcript.decide_held(index, reply) {
            self.changed(index, cx);
            if request.is_posted() {
                self.send_answer(index, &request.id, cx);
                return;
            }
            // Questions from before a restart go to the agent as it resumes, once all are decided.
            cx.emit(SaveThread);
            self.resume_cut_off(true, cx);
            return;
        }
        let Some(request) = self.transcript.answer(index, reply) else { return };
        self.routed.remove(&request.id);
        let sent = self.session.as_ref().map(|session| match reply {
            Reply::Permission(allow) => session.answer(&request, *allow),
            Reply::Prompt(answer) => session.answer_prompt(&request, answer),
        });
        if let Some(Err(err)) = sent {
            let changed = self.push_error(format!("{err:#}"));
            self.changed(changed, cx);
        }
        self.changed(index, cx);
        cx.emit(SaveThread);
    }

    /// Asks `questions` for its agent, which hears the answers in a message.
    pub fn ask_user(&mut self, questions: Vec<ar_agents::Question>, cx: &mut Context<Self>) -> Result<(), String> {
        if !self.transcript.busy || self.stopping {
            return Err("Your turn was stopped, so nothing was asked".into());
        }
        let request = ask_user::request(format!("ask-{}", message_id()), questions);
        tracing::info!(thread = %self.id, request = %request.id, "The agent asks");
        let at = self.transcript.post(request);
        self.changed(at, cx);
        cx.emit(SaveThread);
        Ok(())
    }

    /// Sends the agent what was decided on the questions at `index`, which no call of its waits on.
    fn send_answer(&mut self, index: usize, id: &str, cx: &mut Context<Self>) {
        let Some(asked) = self.transcript.take_decision(index) else { return };
        self.routed.remove(id);
        let text = ask_user::answer(&asked);
        // The answer is for whom the turn was that asked.
        let origin = cut_off_addressee(&self.transcript.items[..index]).map_or(Origin::App, Origin::from);
        self.as_asked(cx, |this, cx| this.deliver(text, origin, cx));
        cx.emit(SaveThread);
    }

    /// Closes the open questions no call waits on, unanswered: something else took the answer's place.
    fn close_questions(&mut self, cx: &mut Context<Self>) {
        if let Some(first) = self.transcript.close_posted() {
            self.changed(first, cx);
            cx.emit(SaveThread);
        }
    }

    /// Says again, to whoever follows the thread once it's loaded, that its open questions wait.
    pub fn follow_open_questions(&self, cx: &mut Context<Self>) {
        for (index, _) in self.transcript.posted() {
            cx.emit(ItemsChanged(index));
        }
    }

    /// Whether whom request `id` asks was told of it.
    pub fn is_routed(&self, id: &str) -> bool {
        self.routed.contains(id)
    }

    /// Decides request `id` its agent waits on, from another thread (its
    /// bot's, or the agent's that started it): the operator stays out of it.
    /// Refused when nothing waits on that request any more, or the decision
    /// doesn't fit it.
    pub fn decide(&mut self, id: &str, decision: &Decision, cx: &mut Context<Self>) -> Result<(), String> {
        let gone = || format!("Request {id} doesn't wait any more: it was answered, or its turn ended");
        let (index, request) = self.transcript.asking(id).ok_or_else(gone)?;
        if self.session.is_none() && !request.is_posted() {
            return Err(gone());
        }
        let reply = decision.reply_to(request).map_err(|why| {
            let asks = ar_agents::decision::Asks::of(request);
            format!("{why}: decide it with {}", ar_tools::threads::tool_for(asks))
        })?;
        self.reply(index, &reply, cx);
        Ok(())
    }

    /// Notes that request `id` went to its bot, or that the operator was told of one no call waits on.
    pub fn route(&mut self, id: String, cx: &mut Context<Self>) {
        self.routed.insert(id);
        if self.transcript.posted().next().is_some() {
            // Not told again after a restart.
            cx.emit(SaveThread);
        }
        cx.notify();
    }

    /// The requests that didn't go to its bot yet, which couldn't take them.
    pub fn unrouted(&self) -> Vec<ar_agents::PermissionRequest> {
        if self.works_for().is_none() {
            return Vec::new();
        }
        self.transcript.requests().filter(|request| !self.routed.contains(&request.id)).cloned().collect()
    }

    /// Whether its agent waits on its bot, which may not have the request yet.
    pub fn asks_bot(&self) -> bool {
        self.works_for().is_some() && self.transcript.requests().next().is_some()
    }

    /// Whether its agent waits on the operator: never a bot's thread's.
    pub fn asks_operator(&self) -> bool {
        self.works_for().is_none() && (self.operator_request().is_some() || self.transcript.holds_questions())
    }

    /// The first request its agent waits on the operator for, if any, and its item.
    pub fn operator_request(&self) -> Option<(usize, &ar_agents::PermissionRequest)> {
        if self.works_for().is_some() {
            return None;
        }
        self.transcript.items.iter().enumerate().find_map(|(index, item)| match item {
            Item::Tool(tool) => Some((index, tool.waiting()?)),
            _ => None,
        })
    }

    /// The rule "Always allow" would add for the tool call at `index`, if it asks.
    pub fn always_rule(&self, index: usize) -> Option<&ar_agents::policy::AllowRule> {
        let Some(Item::Tool(tool)) = self.transcript.items.get(index) else { return None };
        let ToolStatus::Asking(request) = &tool.status else { return None };
        request.always.as_deref()
    }

    /// Allows the tool call at `index`, and from now on what its rule covers in the repo.
    pub fn answer_always(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.operators("always allow what it asks") {
            return;
        }
        if let Some(rule) = self.always_rule(index).cloned()
            && let Err(err) = self.policies.allow(&self.cwd, &self.policy, rule)
        {
            tracing::error!("Could not save the repo's rules: {err}");
        }
        self.answer(index, true, cx);
    }

    /// Adds what to do to the latest error the agent reported, if its adapter knows.
    fn add_hint(&mut self) {
        let adapter = self.agent_kind().and_then(agents::adapter);
        let plan = self.plan_adapter();
        if let (Some(adapter), Some(Item::Error { text, hint: hint @ None, .. })) =
            (adapter, self.transcript.items.last_mut())
        {
            // What the agent knows of its own errors, else what the plan's does.
            *hint = adapter.hint(text).or_else(|| plan.and_then(|plan| plan.hint(text)));
        }
    }

    /// Stops the agent's turn. The agent ends it with an error, which the
    /// thread shows as stopped instead; what waits stays until the next message.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.stop_answering();
        self.stop_with(None, cx);
    }

    /// Stops the agent's turn for `name` (a bot, or another thread's agent),
    /// as the user's Stop does, its running tools with it; the thread's line
    /// says who stopped it and why. Whether a turn was running to stop.
    pub fn stop_for(&mut self, name: &str, reason: Option<&str>, cx: &mut Context<Self>) -> bool {
        self.stop_answering();
        self.stop_named(name, reason, cx)
    }

    fn stop_named(&mut self, name: &str, reason: Option<&str>, cx: &mut Context<Self>) -> bool {
        let running = self.transcript.busy && self.session.is_some();
        let note = match reason.map(str::trim).filter(|reason| !reason.is_empty()) {
            Some(reason) => format!("Stopped by {name}: {reason}"),
            None => format!("Stopped by {name}"),
        };
        self.stop_with(Some(note), cx);
        running
    }

    /// Stops the turn for `by`'s pause, as they would: the operator with a plain Stop. What it was to
    /// answer it answers once it's resumed. Returns whether one ran.
    fn stop_by(&mut self, by: &PausedBy, cx: &mut Context<Self>) -> bool {
        if by.operator {
            let running = self.transcript.busy && self.session.is_some();
            self.stop_with(None, cx);
            return running;
        }
        self.stop_named(&by.name, by.reason.as_deref(), cx)
    }

    fn stop_with(&mut self, note: Option<String>, cx: &mut Context<Self>) {
        self.wait.forget();
        if self.retry.is_some() {
            self.give_up_retry(note, cx);
            return;
        }
        if !self.gated_steps.is_empty() {
            self.drop_gated();
            cx.emit(SaveThread);
            cx.notify();
            return;
        }
        if self.stop_waiting_for_sdk(note.clone(), cx) {
            return;
        }
        if self.restart_message.is_some() {
            self.forget_restart();
            cx.emit(SaveThread);
            cx.notify();
        }
        if !self.transcript.busy || self.session.is_none() || self.stopping {
            return;
        }
        self.stop_note = note;
        // Nothing of the conversation runs while a bot hands over: that is put off, without a notice.
        if let Some(handoff) = &mut self.handoff {
            if !std::mem::replace(&mut handoff.stopped, true)
                && let Some(Err(err)) = self.session.as_ref().map(Session::interrupt)
            {
                tracing::warn!("Could not stop the bot's handoff: {err:#}");
            }
            return;
        }
        // What the agent keeps until its next point is asked back first, to wait with the rest.
        let steps = self.delivery.stopped();
        self.run(steps, cx);
        let Some(session) = &self.session else { return };
        self.stopping = true;
        let action = ThreadAction::SetState { id: self.id.clone(), state: ThreadState::Idle, at: now() };
        if let Err(err) = crate::data::database().apply(&ar_data::Actor::App, &action) {
            tracing::error!("Could not save that the turn was stopped: {err}");
        }
        if let Err(err) = session.interrupt() {
            let changed = self.push_error(format!("{err:#}"));
            self.changed(changed, cx);
        }
    }

    /// Ends the thread's session for good, such as when its bot is deleted:
    /// what waits stays unsent, and the agent goes through the supervisor's
    /// shutdown in the background (asked to finish, then stopped). Its exit
    /// still reaches the thread, which notes a turn it cut short.
    pub fn end_session(&mut self, cx: &mut Context<Self>) {
        self.rollover_check = None;
        self.drop_gated();
        let _ = self.delivery.stopped();
        self.delivery.ended();
        if self.handoff.take().is_some() {
            self.transcript.busy = false;
        }
        self.commands.end();
        (self.sdk, self.first) = (None, None);
        if let Some(session) = self.session.take() {
            self.let_end(session, cx);
        }
        cx.notify();
    }

    /// Stops the process group before its chat's files and records are removed.
    /// No exit or delayed save from this session should reach the deleted chat.
    pub fn stop_for_delete(&mut self, cx: &mut Context<Self>) {
        crate::mcp::close_thread(&self.id);
        self.stop_listening();
        self.stream_save = None;
        // Session's drop stops the supervised process group synchronously.
        self.session = None;
        (self.sdk, self.first) = (None, None);
        let _ = self.delivery.stopped();
        self.delivery.ended();
        self.background_work = 0;
        if self.transcript.busy {
            let first = self.transcript.stopped();
            self.changed(first, cx);
        }
    }

    pub fn set_model(&mut self, id: &str, cx: &mut Context<Self>) {
        self.model_choice = Some(id.to_owned());
        self.picked = true;
        self.save_bots_model();
        if let Some(session) = &self.session
            && session.set_model(id).is_ok()
        {
            let option = self.transcript.models.iter().find(|option| option.id == id);
            self.transcript.model =
                Some(option.and_then(|option| option.model.clone()).unwrap_or_else(|| id.to_owned()));
        }
        cx.notify();
    }

    pub fn set_effort(&mut self, effort: &str, cx: &mut Context<Self>) {
        // Picking makes the thread no longer follow a default of Claude Code's or Codex's: its model stays.
        let own = self.agent_kind() != Some(AgentKind::Hub);
        if own && self.model_choice.is_none() && self.transcript.session_id.is_none() {
            self.model_choice = self.default_choice(cx);
        }
        self.effort_choice = Some(effort.to_owned());
        self.picked = true;
        self.save_bots_model();
        if let Some(session) = &self.session
            && session.set_effort(effort).is_ok()
        {
            self.transcript.effort = Some(effort.to_owned());
        }
        cx.notify();
    }

    /// Has the thread go on with the model and effort of `spec`, as its ticket is run again. One
    /// whose agent isn't there takes them as it's carried on.
    pub fn run_on(&mut self, spec: &AgentSpec, cx: &mut Context<Self>) {
        if self.agent_kind() != Some(spec.kind) {
            self.runs_next = Some(spec.clone());
            return;
        }
        let Some(model) = &spec.model else { return };
        if self.session.is_none() {
            // What the last session said it ran on isn't what the next one does.
            self.transcript.model = None;
            self.transcript.effort = None;
        }
        self.effort_choice = None;
        self.set_model(model, cx);
        if let Some(effort) = &spec.effort {
            self.set_effort(effort, cx);
        }
    }

    fn save_bots_model(&self) {
        if let Some(bot) = &self.bot {
            bot.set_model(self.model_choice.clone(), self.effort_choice.clone());
        }
    }

    /// What a turn of Agent Hub's own agent in a bot's thread starts with. Its
    /// age counts from its first turn since it started here or was switched.
    fn bot_session(&self, prompt: String) -> BotSession {
        let started = self.bot.as_ref().and_then(|bot| {
            let started = bot.session_started();
            if started.is_none() && !self.fresh_session {
                bot.set_session_started(Some(now()));
            }
            started
        });
        BotSession {
            prompt,
            handoff_request: COMPACT_REQUEST.to_owned(),
            handoff_at: handoff_at(),
            handoff_due: needs_rollover(0, started, now()),
        }
    }

    /// A bot on Agent Hub's own agent wrote its handoff (`text`, none if it
    /// couldn't), in the middle of a turn or before one: kept as its
    /// checkpoint, and answered with its instructions and memory as they are
    /// now. Nothing of it shows.
    fn hand_over_in_place(&mut self, text: Option<String>) {
        let Some(bot) = &self.bot else { return };
        if let Some(text) = &text
            && let Err(err) = bot.store.set_checkpoint(&bot.id, text)
        {
            tracing::error!("Could not save the bot {}'s handoff: {err}", bot.id);
        }
        bot.set_session_started(Some(now()));
        tracing::info!(bot = %bot.id, handed_over = text.is_some(), "Bot's conversation is compacted");
        // Its last handoff is in the summary when it wrote one now.
        let prompt = bot.prompt(text.is_some()).unwrap_or_default();
        let summary = text.map(|text| compacted_prompt(&text));
        if let Some(Err(err)) = self.session.as_ref().map(|session| session.answer_handoff(&prompt, summary.as_deref()))
        {
            tracing::warn!("Could not answer the bot's handoff: {err:#}");
        }
    }

    /// Switches the running session to the app's permission mode when it
    /// changed in the settings since, before the next message goes.
    fn follow_permission_mode(&mut self) {
        let mode = permission_mode();
        let Some(session) = self.session.as_ref().filter(|_| self.session_mode != Some(mode)) else { return };
        match session.set_permission_mode(mode) {
            Ok(true) => self.session_mode = Some(mode),
            // The agent can't switch while it runs: its next session starts with it.
            Ok(false) => {}
            Err(err) => tracing::warn!("Couldn't switch the permission mode: {err:#}"),
        }
    }

    /// The agent, model and effort picked for the thread (none for the defaults).
    pub fn choice(&self) -> (Option<AgentKind>, Option<String>, Option<String>) {
        (self.agent_kind(), self.model_choice.clone(), self.effort_choice.clone())
    }

    /// Switches the thread to the agent `kind` with `model` and `effort`,
    /// before its first message, as a task asks.
    pub fn choose(&mut self, kind: AgentKind, model: Option<String>, effort: Option<String>) -> bool {
        let Some(index) = self.agents.iter().position(|agent| agent.kind == kind) else { return false };
        if !self.transcript.items.is_empty() || self.session.is_some() {
            return index == self.active;
        }
        self.active = index;
        self.picked = true;
        self.model_choice = model;
        self.effort_choice = effort;
        true
    }

    /// Marks the items from `first` on as changed, to save and show.
    fn changed(&mut self, first: usize, cx: &mut Context<Self>) {
        self.wrote(first, cx);
        cx.notify();
    }

    /// Tells the chat that items from `first` on changed, and nothing else of the thread did:
    /// without a `notify`, which would redraw the window for a thread that isn't on screen.
    fn wrote(&mut self, first: usize, cx: &mut Context<Self>) {
        if first < self.transcript.items.len() {
            self.unsaved_from = Some(self.unsaved_from.map_or(first, |from| from.min(first)));
        }
        cx.emit(ItemsChanged(first));
    }
}

/// What the chat shows as sent to an agent whose conversation the app stores,
/// that its conversation doesn't hold: the turn ended before the agent took it
/// in, as when the app was killed while the agent started or summarized.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Unheard {
    /// What a fresh session was to start from.
    handoff: Option<String>,
    messages: Vec<UnheardMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnheardMessage {
    text: String,
    /// The user wrote it.
    users: bool,
    /// Its files, as the chat names them.
    files: Vec<String>,
    images: Vec<PathBuf>,
}

impl Unheard {
    /// What's unheard of a session's `items`, those after the last message it
    /// heard: all since the session started, if it started among them.
    fn of(items: &[Item]) -> Self {
        let fresh = items.iter().rposition(|item| matches!(item, Item::FreshSession { .. }));
        let mut unheard = Self::default();
        for item in &items[fresh.unwrap_or_default()..] {
            match item {
                Item::FreshSession { handoff, .. } => unheard.handoff.clone_from(handoff),
                // The app's own word to go on says nothing the next message doesn't.
                Item::User { text, origin, .. } if AppPrompt::of(text, *origin).is_some() => {}
                Item::User { text, attachments, images, origin, cards, .. } => unheard.messages.push(UnheardMessage {
                    text: if ar_agents::delivery::is_batch(text, cards) {
                        ar_agents::delivery::after_users(text)
                    } else {
                        text.clone()
                    },
                    users: origin.is_user(),
                    files: attachments.clone(),
                    images: images.clone(),
                }),
                _ => {}
            }
        }
        unheard
    }

    /// Without what `message`, sent now, says itself: the handoff, or the last message tried again,
    /// which for the user's is their last: the updates that went along come after it.
    fn without(mut self, message: &Queued) -> Self {
        self.handoff = self.handoff.filter(|handoff| *handoff != message.text);
        let last = self.messages.iter().rposition(|last| last.users || !message.origin.is_user());
        if let Some(at) = last
            && self.messages[at].text == message.text
            && self.messages[at].images == message.images
        {
            self.messages.remove(at);
        }
        self
    }

    fn images(&self) -> impl Iterator<Item = &PathBuf> {
        self.messages.iter().flat_map(|message| &message.images)
    }

    /// `text`, with what's unheard ahead of it.
    fn before(&self, text: &str) -> String {
        let mut parts: Vec<String> = self.handoff.iter().cloned().collect();
        if !self.messages.is_empty() {
            parts.push(UNHEARD_NOTE.to_owned());
            for message in &self.messages {
                parts.push(message.text.clone());
                parts.extend(message.files.iter().map(|file| format!("[Attached file: {file}]")));
            }
            parts.push(UNHEARD_END.to_owned());
        }
        parts.push(text.to_owned());
        parts.join("\n\n")
    }
}

/// Goes ahead of the messages an agent didn't get, and after them.
const UNHEARD_NOTE: &str = "Agent Hub: this was sent to you before and didn't reach you:";
const UNHEARD_END: &str = "Agent Hub: that's all of it. What's sent now:";

/// A submitted decision or a restarted session makes the old request unanswerable.
fn worker_request_waits(request: &WorkerRequest) -> bool {
    crate::data::database()
        .read(|read| {
            let Some(thread) = read.get::<thread_data::StoredThread>(&request.thread)? else { return Ok(false) };
            let items = thread_data::transcript(read, &request.thread, request.index..request.index + 1)?;
            Ok(matches!(items.first(), Some(Item::Tool(tool)) if tool.waiting().is_some_and(|ask| {
                // The restarted session asks again what a call waited on.
                ask.id == request.id && (ask.is_posted() || !thread.meta.resume_on_start)
            })))
        })
        .unwrap_or_else(|err| {
            tracing::error!("Could not check the worker's waiting request: {err}");
            true
        })
}

/// The threads that one limit paused, until the same time.
struct PausedTogether<'a> {
    /// Whose limit it is, whichever agents run on that plan.
    plan: Option<Provider>,
    /// The plan's name, or the agent's on neither provider's model.
    name: &'static str,
    until: Option<i64>,
    notices: Vec<&'a PauseNotice>,
}

/// Resolves pauses from the local thread records, which also cover source
/// threads that have not been opened since a restart.
fn render_pause_notices(mut message: Queued) -> Option<Queued> {
    // When the same thread is watched both ways, show the task's label and link.
    message.pauses.sort_by_key(|notice| notice.origin != Origin::Task);
    message.origin = Origin::Thread;
    let prompts = crate::data::database().read(|read| {
        let mut groups: Vec<PausedTogether<'_>> = Vec::new();
        let mut seen = HashSet::new();
        for notice in &message.pauses {
            let Some(thread) = read.get::<thread_data::StoredThread>(&notice.thread)? else { continue };
            let Some(pause) = thread.meta.paused.filter(|pause| pause.since == notice.since) else { continue };
            if notice.origin == Origin::Task {
                message.origin = Origin::Task;
            }
            if !seen.insert(&notice.thread) {
                continue;
            }
            let plan = thread.meta.agent.plan(thread.meta.model.as_deref());
            let name = plan.map_or(thread.meta.agent.name(), Provider::name);
            match groups.iter_mut().find(|group| group.name == name && group.until == pause.until) {
                Some(group) => group.notices.push(notice),
                None => groups.push(PausedTogether { plan, name, until: pause.until, notices: vec![notice] }),
            }
        }
        message.cards.clear();
        Ok(groups
            .into_iter()
            .map(|PausedTogether { plan, name: plan_name, until, notices }| {
                let when = until
                    .and_then(|until| jiff::Timestamp::from_second(until).ok())
                    .map_or_else(|| "when the limit resets".to_owned(), |until| format!("at {until}"));
                // ChatGPT's says which window; Claude's repeats the heading.
                let reason = plan
                    .filter(|plan| *plan == Provider::ChatGpt)
                    .and_then(|plan| read.get::<ar_data::usage::PlanUsage>(plan.id()).ok().flatten())
                    .and_then(|usage| usage.status.limited)
                    .filter(|limit| limit.until == until)
                    .and_then(|limit| limit.reason);
                let mut labels: Vec<_> = notices.iter().map(|notice| notice.label.as_str()).collect();
                let last = labels.pop().expect("each group starts with one notice");
                let heading = if labels.is_empty() {
                    format!("{last} is paused: {plan_name}'s usage limit is reached.")
                } else {
                    format!("{} and {last} are paused: {plan_name}'s usage limit is reached.", labels.join(", "))
                };
                for notice in &notices {
                    let mut card = notice.card.clone();
                    card.text = reason
                        .clone()
                        .unwrap_or_else(|| format!("{plan_name}'s usage limit is reached. Resumes {when}."));
                    message.cards.push(card);
                }
                let resumes = if notices.len() == 1 { "It goes on by itself" } else { "They go on by themselves" };
                let threads =
                    notices.iter().map(|notice| format!("\"{}\"", notice.thread)).collect::<Vec<_>>().join(", ");
                // What had room as they paused, by routing's rules: offered, not taken.
                let offer = notices.iter().find_map(|notice| notice.offer.as_ref());
                if let Some(offer) = offer {
                    let on = offer.to.plan(offer.model.as_deref()).map_or(offer.to.name(), Provider::name);
                    let with = offer
                        .model
                        .as_ref()
                        .map_or_else(|| format!("agent \"{}\"", offer.to.id()), |model| format!("model \"{model}\""));
                    format!(
                        "{heading} {}. {resumes} {when}, and nothing moves unless you ask: {on} has room, \
                         so to go on with it now, use thread_continue_with with a thread from {threads} \
                         and {with}.",
                        offer.reason
                    )
                } else {
                    let detail =
                        reason.map_or_else(String::new, |reason| format!(" {}.", reason.trim_end_matches('.')));
                    format!(
                        "{heading}{detail} {resumes} {when}. To go on sooner, use thread_continue_with with \
                         a thread from {threads} and a model whose plan has room (usage_status shows which)."
                    )
                }
            })
            .collect::<Vec<_>>())
    });
    let prompts = match prompts {
        Ok(prompts) => prompts,
        Err(err) => {
            tracing::error!("Could not check the threads in a usage-limit notice: {err}");
            return None;
        }
    };
    if prompts.is_empty() {
        return None;
    }
    message.text = prompts.join("\n\n");
    Some(message)
}

fn notice_clock() -> i64 {
    i64::try_from(now_millis()).unwrap_or(i64::MAX)
}

fn running_event(origin: Origin) -> ThreadEvent {
    if origin == Origin::Thread { ThreadEvent::Corresponding } else { ThreadEvent::Running }
}

/// The previous process owned its outstanding requests. Ask the resumed
/// session to issue fresh requests so decisions go through the normal live
/// CLI, policy and bot routing again.
fn restart_message(items: &[Item], has_session: bool, hold_questions: bool) -> String {
    let mut message = RESTART_MESSAGE.to_owned();
    let turn = items.iter().rposition(|item| matches!(item, Item::User { .. }));
    if let Some(index) = turn
        && !has_session
        && let Item::User { text, .. } = &items[index]
    {
        // Updates sent with the user's message came to the agent in the same prompt.
        let own = |item: &Item| matches!(item, Item::User { origin: Origin::User, .. });
        let before = index.checked_sub(1).map(|before| &items[before]).filter(|item| own(item) && !own(&items[index]));
        let text = match before {
            Some(Item::User { text: first, .. }) => format!("{first}\n\n{text}"),
            _ => text.clone(),
        };
        let _ = write!(message, "\n\nThe interrupted message was:\n{text}");
    }
    let mut requests = items[turn.map_or(0, |index| index + 1)..]
        .iter()
        .filter_map(|item| match item {
            Item::Tool(tool) => match &tool.status {
                // Questions held for the user's answer aren't asked again.
                ToolStatus::Asking(request)
                    if !(hold_questions && matches!(request.prompt, Some(ar_agents::Prompt::Questions { .. }))) =>
                {
                    Some(request)
                }
                _ => None,
            },
            _ => None,
        })
        .peekable();
    if requests.peek().is_some() {
        message.push_str(
            "\n\nReissue these unanswered requests through your tools before continuing. \
                          They still need a decision.",
        );
        for request in requests {
            let _ = write!(message, "\n- {}: {}", request.tool, request.input);
            if let Some(prompt) = &request.prompt
                && let Ok(json) = serde_json::to_string(prompt)
            {
                let _ = write!(message, "\n  {json}");
            }
        }
    }
    message
}

/// What the user decided on the questions the agent asked before the app
/// restarted, for its resume message: each question with its answer as given,
/// every pick and their own words verbatim, or `null` when they skipped it.
fn held_note(decided: &[ar_agents::transcript::Asked]) -> String {
    if decided.is_empty() {
        return String::new();
    }
    let mut note = String::from(HELD_NOTE);
    for asked in decided {
        for (at, question) in asked.questions.iter().enumerate() {
            let answer = asked.answers.as_ref().and_then(|answers| answers.get(at));
            let _ = write!(
                note,
                "\n- {}: {}",
                serde_json::Value::String(question.question.clone()),
                serde_json::to_string(&answer).unwrap_or_else(|_| "null".into())
            );
        }
    }
    note
}

/// What a call of a tool the app runs has to say to the agent.
enum AppCall {
    Progress(String),
    Done(Vec<ToolContent>, bool),
}

/// Held for as long as a call is waited on: dropping it stops the call.
#[derive(Default)]
struct CallGuard(Arc<AtomicBool>);

impl Drop for CallGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Opens what the user decided on questions that waited through a restart.
const HELD_NOTE: &str = "\n\nWhile Agent Hub was closed, you asked the user these questions, and they have \
     been decided (the answer to each as picked and typed, or null when skipped). Don't ask them again:";

/// A message the app sends for the user to keep the agent going: the
/// conversation shows it as a quiet line rather than a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppPrompt {
    /// The usage limit that paused the thread reset.
    LimitReset,
    /// The app restarted while the agent worked.
    Restarted,
    /// The user carried on with a turn that was cut short.
    CarriedOn,
    /// Someone's pause that cut off a turn was lifted.
    Resumed,
    /// The app tried a turn again after a sign-in error.
    Retried,
    /// A bot ended its turn on the user's message without answering it.
    Unanswered,
}

impl AppPrompt {
    /// Which of the app's prompts `text` is, if the app sent it (not the user typing the same).
    pub fn of(text: &str, origin: Origin) -> Option<Self> {
        // What has a turn go on is for whom the turn was.
        if origin != Origin::App && origin.addressee().is_none() {
            return None;
        }
        match text {
            LEGACY_LIMIT_RESET_MESSAGE | LIMIT_CONTINUE_MESSAGE => Some(Self::LimitReset),
            CARRY_ON_MESSAGE => Some(Self::CarriedOn),
            RESUME_MESSAGE => Some(Self::Resumed),
            RETRY_MESSAGE => Some(Self::Retried),
            UNANSWERED_MESSAGE => Some(Self::Unanswered),
            // With what the agent is to do again, which the conversation doesn't show.
            text if text.starts_with(RESTART_OPENING) => Some(Self::Restarted),
            _ => None,
        }
    }

    /// What the line says happened.
    pub fn label(self) -> &'static str {
        match self {
            Self::LimitReset => "Usage limit reset",
            Self::Restarted => "Agent Hub restarted",
            Self::CarriedOn => "Turn cut short",
            Self::Resumed => "Resumed after a pause",
            Self::Retried => "Tried again after a sign-in error",
            Self::Unanswered => "Asked for an answer",
        }
    }
}

/// What a thread someone paused mid-turn tells its agent as it's resumed.
const RESUME_MESSAGE: &str = "Your work was paused before you finished, and has been resumed now. Carry on where you left off, and re-run any \
     command that was cut off.";

/// What a thread whose turn failed on a passing sign-in error tells its agent as the app tries again.
const RETRY_MESSAGE: &str = "Your last turn was cut off by a sign-in error. Carry on where you left off.";

/// What a bot is told when its turn on the user's message ends without a reply.
const UNANSWERED_MESSAGE: &str = "Your turn ended without a reply to the user's message. They are always answered: reply to it now (thread_read \
     has it, if you don't see it).";

/// How the reason ends for going on with another agent after a usage limit: whose it is comes before.
pub const LIMIT_REACHED: &str = "reached its usage limit";

/// How many times a turn is tried again after a passing error.
pub const RETRY_ATTEMPTS: u32 = 3;

/// How the failed or stopped turn that ends a thread goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Again {
    /// It did nothing yet but talk: the message at this place goes again, in place of the one there.
    InPlace(usize),
    /// Its work stays, and the agent is told to carry on ([`CARRY_ON_MESSAGE`]).
    CarryOn,
    /// It never started: what it was for still waits, and goes.
    Release,
}

/// Where the lines that say the last turn failed or was stopped start: the end, without any.
fn failure_start(items: &[Item]) -> usize {
    let says_so = |item: &Item| match item {
        Item::Error { .. } => true,
        Item::Notice { text } => text.starts_with("Stopped"),
        _ => false,
    };
    items.iter().rposition(|item| !says_so(item)).map_or(0, |at| at + 1)
}

/// What a thread waits out before it tries again, and when that is, in a few words.
pub fn retry_text(retry: &Retry, now: i64) -> String {
    let at = crate::usage::clock_time(retry.at, now);
    let of = |what: &str| format!("{what} · next try {at} ({} of {RETRY_ATTEMPTS})", retry.attempt);
    match retry.why {
        PassingError::SignIn => of("sign-in renewal failed"),
        PassingError::Busy => of("the provider had an error"),
        PassingError::Unreachable => format!("no connection · next try {at}"),
    }
}

/// How long before try number `attempt` (from 1), in seconds. Without a network: 5, 10, 20, 40, then
/// 55 each time, for as long as it takes. Else 30, 60, then 120, and none after.
/// Debug builds take `AGENT_HUB_RETRY_DELAYS` (seconds, comma separated) instead, for the UI checks,
/// the last one for all that follow without a network.
fn retry_base(why: PassingError, attempt: u32) -> Option<u64> {
    let forever = why == PassingError::Unreachable;
    if attempt == 0 || (attempt > RETRY_ATTEMPTS && !forever) {
        return None;
    }
    #[cfg(debug_assertions)]
    if let Ok(delays) = std::env::var("AGENT_HUB_RETRY_DELAYS") {
        let mut delays = delays.split(',');
        let last = delays.clone().next_back().filter(|_| forever);
        return delays.nth(attempt as usize - 1).or(last)?.trim().parse().ok();
    }
    if forever {
        // With what's added by thread, at most a minute.
        return Some((5 << (attempt - 1).min(4)).min(55));
    }
    Some(30 << (attempt - 1))
}

/// The wait before try `attempt` of `thread`: its base and up to 5 s more, which
/// differs per thread, so threads that failed together don't come back together.
fn retry_delay(why: PassingError, attempt: u32, thread: &str) -> Option<Duration> {
    let base = retry_base(why, attempt)?;
    let jitter = if cfg!(debug_assertions) && std::env::var_os("AGENT_HUB_RETRY_DELAYS").is_some() {
        0
    } else {
        thread.bytes().fold(u64::from(attempt), |sum, byte| sum.wrapping_mul(31).wrapping_add(u64::from(byte))) % 6
    };
    Some(Duration::from_secs(base + jitter))
}

/// What the app adds to the prompt of an agent of `kind`. Hub has the app's `context` (a bot's own part goes to
/// it apart, as [`StartOptions::bot`]). An installed agent keeps its own prompt: only a bot's gets more, what
/// makes it that `bot`.
fn added_prompt(kind: AgentKind, bot: Option<&str>, context: impl FnOnce() -> String) -> Option<String> {
    match (kind, bot) {
        (AgentKind::Hub, _) => Some(context()),
        (AgentKind::Claude, Some(bot)) => Some(format!("{bot}\n\n{BOT_COMMANDS}")),
        (AgentKind::Codex, bot) => bot.map(str::to_owned),
        (AgentKind::Claude, None) => None,
    }
}

/// For bots on Claude Code, whose commands otherwise keep the user's messages waiting.
const BOT_COMMANDS: &str = "Run any command that may take over 10 seconds with `run_in_background: true` and end your turn: you're \
                            woken when it ends, and the user can reach you meanwhile.";

/// How every restart message opens, those sent by earlier versions too.
const RESTART_OPENING: &str = "Agent Hub restarted while you were working.";

const RESTART_MESSAGE: &str = "Agent Hub restarted while you were working. Carry on from where you left off. A command you had running was probably cut off: check whether it's still running before you run it again.";

/// What a thread cut short tells its agent when the user carries on.
const CARRY_ON_MESSAGE: &str = "Your last turn was cut short before it finished. Carry on where you left off.";
/// The reset note accompanies the continuation or the first message from the queue.
const LIMIT_RESET_NOTE: &str = "Your usage limit has reset.";
pub const LIMIT_CONTINUE_MESSAGE: &str =
    "Your last turn was cut short before it finished. Your usage limit has reset. Carry on where you left off.";
const LEGACY_LIMIT_RESET_MESSAGE: &str = "Your usage limit has reset. Carry on where you left off.";
/// How often a paused thread has its agent's usage read again, in seconds.
const LIMIT_CHECK: i64 = 300;
/// How often, at most, a paused thread looks at the wall clock, in seconds.
const LIMIT_TICK: i64 = 30;
/// How many times in a row a thread goes on by itself after a usage limit
/// refuses it again, before it waits for the user.
const MAX_AUTO_RESUMES: u32 = 5;
/// How long Agent Hub's own agent stays off a plan that charged usage credits without saying when it resets, in seconds.
const CREDITS_HOLD: i64 = 5 * 3600;

/// How long after a limit's reset a paused thread goes on, in seconds.
const LIMIT_GRACE: i64 = 15;
/// Minimum time between automatic starts after usage resets.
const LIMIT_RESUME_SPACING: Duration = Duration::from_secs(30);
/// How long what an agent writes may go unsaved: a crash loses at most this much of it.
const STREAM_SAVE: Duration = Duration::from_secs(1);

/// Bound the wait for agents whose context report is late or missing.
const ROLLOVER_CHECK_WAIT: Duration = Duration::from_secs(1);

/// Whether `event` is the agent writing: its reply or its thinking, its own or a subagent's.
fn writes(event: &Event) -> bool {
    match event {
        Event::TextStarted | Event::TextDelta(_) | Event::ThinkingStarted | Event::ThinkingDelta(_) => true,
        Event::Subagent { event, .. } => writes(event),
        _ => false,
    }
}

/// Whether `event` only adds words to what the agent is already writing.
fn more_words(event: &Event) -> bool {
    match event {
        Event::TextDelta(_) | Event::ThinkingDelta(_) => true,
        Event::Subagent { event, .. } => more_words(event),
        _ => false,
    }
}

/// How long an agent whose session ends for good has to finish, as when the app quits.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// The folder a thread works in, as the agent that carries it on reads it:
/// where, its branch, and what git says of it (the changes not committed,
/// with how many lines each adds and removes, and the commits since its
/// base), as the app last read them.
fn folder_state(info: &ar_repo::files::WorkspaceInfo, changes: &ar_repo::files::Changes) -> String {
    let mut text = info.folder.display().to_string();
    if let Some(main) = &info.worktree_of {
        let _ = write!(text, ", a git worktree of {}", main.display());
    }
    if let Some(branch) = &info.branch {
        let _ = write!(text, ", on the branch {branch}");
    }
    if info.root.is_none() {
        text.push_str("\nIt isn't in a git repository.");
        return text;
    }
    if changes.files.is_empty() {
        text.push_str("\n\ngit status: nothing uncommitted, as Agent Hub last read it.");
    } else {
        let _ = write!(
            text,
            "\n\ngit status and diff stat against HEAD, as Agent Hub last read them ({} files not committed):",
            changes.files.len()
        );
        for file in &changes.files {
            let _ = write!(text, "\n{} {} | +{} -{}", file.kind.letter(), file.path, file.additions, file.deletions);
        }
    }
    if !changes.commits.is_empty() {
        let base = info.base_branch.as_deref().unwrap_or("its base");
        let _ = write!(text, "\n\nCommits since {base}, newest first:");
        for commit in &changes.commits {
            let _ = write!(text, "\n{} {}", commit.short_id(), commit.subject);
        }
    }
    text
}

/// An id for a message on its way to the agent.
fn message_id() -> String {
    ar_store::threads::new_thread_id(now_millis())
}

/// The image file at `path`, to send along with a message; its path, which
/// the agent can read itself, when it can't be read or isn't an image it takes.
fn image(path: &Path) -> Attachment {
    let extension = path.extension().and_then(|ext| ext.to_str()).map(str::to_ascii_lowercase);
    let media_type = match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => return Attachment::Path(path.to_path_buf()),
    };
    match std::fs::read(path) {
        Ok(data) => Attachment::Image(Image { media_type, data }),
        Err(err) => {
            tracing::warn!("Could not read the image {}: {err}", path.display());
            Attachment::Path(path.to_path_buf())
        }
    }
}

#[cfg(test)]
thread_local! {
    static TEST_PERMISSION_MODE: std::cell::Cell<Option<PermissionMode>> = const { std::cell::Cell::new(None) };
}

/// What every agent may do without asking, as the settings say.
fn permission_mode() -> PermissionMode {
    // The settings are every test's, so a test says its own.
    #[cfg(test)]
    if let Some(mode) = TEST_PERMISSION_MODE.get() {
        return mode;
    }
    crate::data::settings().read(|settings| settings.permission_mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asking(name: &str, prompt: Option<ar_agents::Prompt>) -> Item {
        let mut tool = ar_agents::transcript::Tool::started(ar_agents::ToolCall {
            id: "t".into(),
            name: name.into(),
            label: name.into(),
            server: None,
            kind: ar_agents::ToolKind::Other,
            summary: String::new(),
            input: "{}".into(),
        });
        tool.status = ToolStatus::Asking(ar_agents::PermissionRequest {
            id: format!("req-{name}"),
            tool_call_id: None,
            tool: name.into(),
            kind: ar_agents::ToolKind::Other,
            summary: String::new(),
            input: "{}".into(),
            always: None,
            prompt,
        });
        Item::Tool(Box::new(tool))
    }

    #[test]
    fn a_restart_does_not_ask_again_the_questions_held_for_the_user() {
        let question = ar_agents::Question {
            question: "Which color?".into(),
            header: "Color".into(),
            options: Vec::new(),
            multiple: false,
        };
        let items = [
            Item::User {
                text: "go".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                rewind: None,
                origin: Origin::User,
                cards: Vec::new(),
                at: None,
            },
            asking("AskUserQuestion", Some(ar_agents::Prompt::Questions { questions: vec![question.clone()] })),
            asking("Bash", None),
        ];
        // Held, the questions aren't reissued (the agent asking them again was met with a decline
        // for the user who couldn't tell it from the card above); approvals still are.
        let held = restart_message(&items, true, true);
        assert!(held.contains("Bash:") && !held.contains("AskUserQuestion"), "{held}");
        let all = restart_message(&items, true, false);
        assert!(all.contains("Bash:") && all.contains("AskUserQuestion:"), "{all}");
    }

    #[test]
    fn what_the_user_decided_on_held_questions_goes_to_the_agent_verbatim() {
        use ar_agents::transcript::Asked;
        let ask = |text: &str| ar_agents::Question {
            question: text.into(),
            header: String::new(),
            options: Vec::new(),
            multiple: true,
        };
        assert_eq!(held_note(&[]), "");
        let note = held_note(&[Asked {
            questions: vec![ask("Which platforms?"), ask("Which \"color\"?")],
            answers: Some(vec![
                ar_agents::Answer { picked: vec!["Linux".into(), "macOS".into()], typed: " FreeBSD, \"BeOS\" ".into() },
                ar_agents::Answer::default(),
            ]),
        }]);
        assert!(note.starts_with(HELD_NOTE), "{note}");
        assert!(
            note.contains(r#"- "Which platforms?": {"picked":["Linux","macOS"],"typed":" FreeBSD, \"BeOS\" "}"#),
            "{note}"
        );
        let skipped = held_note(&[Asked { questions: vec![ask("Which?")], answers: None }]);
        assert!(skipped.ends_with(r#"- "Which?": null"#), "{skipped}");
    }

    #[test]
    fn a_restored_first_message_starts_as_it_was_decided() {
        let kept = FirstStart { worktree: false };
        // No worktree survives the restart.
        assert_eq!(restored_start(Some(kept), true, true), kept);
        // A record from before the decision was kept starts as a new ticket does.
        assert_eq!(restored_start(None, true, true), FirstStart { worktree: true });
        assert_eq!(restored_start(None, true, false), FirstStart { worktree: false });
        // Not a ticket's first message: nothing to start specially.
        assert_eq!(restored_start(Some(kept), false, true), kept);
        assert_eq!(restored_start(Some(FirstStart { worktree: true }), false, true), kept);
    }

    fn said(who: &str, text: &str) -> Item {
        let mut transcript = Transcript::default();
        if who == "user" {
            transcript.push_user(text.into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        } else {
            transcript.apply(Event::TextDelta(text.into()));
        }
        transcript.items.remove(0)
    }

    #[test]
    fn a_chats_first_turn_makes_the_request_for_its_name() {
        let first =
            [said("user", "Fix the login bug"), said("agent", "Check the cookie."), said("agent", "Then retry.")];
        let request = first_turn_title_request(&first, 0).unwrap();
        assert_eq!(request.user, "Fix the login bug");
        assert_eq!(request.reply, "Check the cookie.\n\nThen retry.");
        // Once: after a second message the chat has had its turn, and isn't asked again.
        let second = [first.as_slice(), &[said("user", "And then?"), said("agent", "Done.")]].concat();
        assert_eq!(first_turn_title_request(&second, 0), None);
        // Nor one whose earlier messages aren't at hand.
        assert_eq!(first_turn_title_request(&first, 40), None);
        // Nothing to name it from yet: no reply, or no words.
        assert_eq!(first_turn_title_request(&first[..1], 0), None);
        assert_eq!(first_turn_title_request(&[said("user", "  "), said("agent", "Hi")], 0), None);
        assert_eq!(first_turn_title_request(&[said("user", "Hi"), said("agent", " ")], 0), None);
    }

    #[test]
    fn what_the_agent_writes_is_saved_as_it_streams() {
        assert!(writes(&Event::TextDelta("Hel".into())));
        assert!(writes(&Event::ThinkingDelta("Hmm".into())));
        let nested = Event::Subagent { tool_call_id: "t".into(), event: Box::new(Event::TextDelta("x".into())) };
        assert!(writes(&nested));
        assert!(!writes(&Event::TurnFinished { error: None }));
    }

    fn pause_source(label: &str) -> (Queued, ThreadMeta) {
        let since = 1_796_144_000;
        let thread = ar_store::threads::new_thread_id(now_millis());
        let meta = serde_json::from_value(serde_json::json!({
            "id": thread,
            "agent": AgentKind::Codex,
            "title": label,
            "created": since,
            "updated": since,
            "state": "paused",
            "paused": {"since": since, "until": 1_796_144_400},
        }))
        .unwrap();
        let card = MessageCard { title: label.into(), text: String::new(), source: None };
        let pause = PauseNotice { origin: Origin::Task, thread, since, label: label.into(), card, offer: None };
        let queued = Queued {
            id: message_id(),
            text: String::new(),
            attachments: Vec::new(),
            images: Vec::new(),
            origin: Origin::Task,
            cards: Vec::new(),
            pauses: vec![pause],
        };
        (queued, meta)
    }

    fn busy_bot() -> Delivery {
        let mut delivery = Delivery::default();
        delivery.set_pause_renderer(render_pause_notices);
        let turn = Queued {
            id: message_id(),
            text: "Already working".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            origin: Origin::User,
            cards: Vec::new(),
            pauses: Vec::new(),
        };
        assert!(matches!(delivery.deliver(turn).as_slice(), [Step::Start, Step::Send(_)]));
        delivery
    }

    #[test]
    fn a_pause_queued_while_a_bot_is_busy_is_dropped_if_the_worker_resumed() {
        let hub = crate::data::database();
        let repo = PathBuf::from("/test/pause-notices");
        let (notice, mut meta) = pause_source("t86");
        hub.apply(&ar_data::Actor::App, &ThreadAction::Create { repo: repo.clone(), meta: meta.clone() }).unwrap();
        let mut delivery = busy_bot();
        assert_eq!(delivery.deliver(notice), []);
        assert_eq!(delivery.pending().count(), 1);
        meta.paused = None;
        meta.state = ThreadState::Running;
        hub.apply(&ar_data::Actor::App, &ThreadAction::Save { repo, meta }).unwrap();

        assert_eq!(delivery.observe(&Event::TurnFinished { error: None }), []);
        assert!(delivery.is_free());
    }

    #[test]
    fn the_bot_gets_one_notice_for_workers_waiting_on_the_same_limit() {
        let hub = crate::data::database();
        let mut delivery = busy_bot();
        let mut threads = Vec::new();
        for label in ["t86", "t123", "t129", "t131"] {
            let (notice, meta) = pause_source(label);
            threads.push(meta.id.clone());
            let repo = PathBuf::from("/test/pause-notices");
            hub.apply(&ar_data::Actor::App, &ThreadAction::Create { repo, meta }).unwrap();
            assert_eq!(delivery.deliver(notice), []);
            if label == "t86" {
                assert_eq!(
                    delivery.deliver(Queued {
                        id: message_id(),
                        text: "The docs are ready".into(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                        origin: Origin::Task,
                        cards: Vec::new(),
                        pauses: Vec::new(),
                    }),
                    []
                );
            }
        }

        let steps = delivery.observe(&Event::TurnFinished { error: None });
        let [Step::Send(notice)] = steps.as_slice() else { panic!("expected one notice, got {steps:?}") };
        assert!(notice.text.starts_with("t86, t123, t129 and t131 are paused: ChatGPT's usage limit is reached."));
        assert!(notice.text.contains("2026-12-01T17:00:00Z"));
        assert!(notice.text.contains("thread_continue_with") && notice.text.contains("usage_status"));
        assert!(threads.iter().all(|thread| notice.text.contains(thread)));
        assert_eq!(notice.cards.len(), 4);
        assert_eq!(delivery.pending().count(), 1);
        assert!(matches!(
            delivery.observe(&Event::TurnFinished { error: None }).as_slice(),
            [Step::Send(message)] if message.text == "The docs are ready"
        ));
    }

    #[test]
    fn hub_with_room_on_its_other_plan_is_offered_with_the_model_to_name() {
        let (mut notice, meta) = pause_source("t210");
        let repo = PathBuf::from("/test/pause-offers-hub");
        crate::data::database().apply(&ar_data::Actor::App, &ThreadAction::Create { repo, meta }).unwrap();
        notice.pauses[0].offer = Some(ar_agents::delivery::LimitOffer {
            to: AgentKind::Hub,
            model: Some("claude-code/default".into()),
            reason: "ChatGPT hit its 5-hour limit (resets 14:30)".into(),
        });
        let text = render_pause_notices(notice).unwrap().text;
        assert!(text.contains("Claude has room"), "{text}");
        assert!(text.ends_with("and model \"claude-code/default\"."), "{text}");
    }

    #[test]
    fn the_bot_hears_of_the_agent_with_room_it_may_continue_with() {
        let hub = crate::data::database();
        let mut delivery = busy_bot();
        let (mut notice, meta) = pause_source("t209");
        let thread = meta.id.clone();
        hub.apply(&ar_data::Actor::App, &ThreadAction::Create { repo: PathBuf::from("/test/pause-offers"), meta })
            .unwrap();
        notice.pauses[0].offer = Some(ar_agents::delivery::LimitOffer {
            to: AgentKind::Claude,
            model: None,
            reason: "ChatGPT hit its 5-hour limit (resets 14:30)".into(),
        });
        assert_eq!(delivery.deliver(notice), []);

        let steps = delivery.observe(&Event::TurnFinished { error: None });
        let [Step::Send(notice)] = steps.as_slice() else { panic!("expected the notice, got {steps:?}") };
        assert!(
            notice.text.starts_with(
                "t209 is paused: ChatGPT's usage limit is reached. ChatGPT hit its 5-hour limit (resets 14:30). \
                 It goes on by itself"
            ),
            "{}",
            notice.text
        );
        assert!(notice.text.contains("nothing moves unless you ask: Claude has room"), "{}", notice.text);
        assert!(
            notice.text.contains(&format!("thread_continue_with with a thread from \"{thread}\" and agent \"claude\""))
        );
    }
}

/// A bot's thread run against `scripts/fake-claude.py`, the stand-in for
/// Claude Code that the UI checks use: a message with `fills` makes it
/// report just over 150,000 tokens, so it hands over to a fresh session.
#[cfg(all(test, unix))]
mod handoff_tests {

    use gpui::TestAppContext;

    use ar_store::bots::NewBot;

    use super::*;

    /// What the stand-in writes when asked to hand over.
    const HANDOFF: &str = "Carry on: watch the index.";

    struct Bench {
        cx: TestAppContext,
        runner: Entity<ThreadRunner>,
        bots: BotStore,
        _dir: tempfile::TempDir,
    }

    impl Bench {
        /// The thread of a bot named Keeper, before its first message.
        fn new() -> Self {
            Self::opened(None)
        }

        /// The thread of a bot named Keeper as the app opens it: with
        /// `waiting`, a message that waited for its agent since the app's
        /// last run.
        fn opened(waiting: Option<&str>) -> Self {
            let cx = TestAppContext::single();
            let dir = tempfile::tempdir().unwrap();
            // The bot is this test's own; the settings are every test's.
            let hub = Arc::new(ar_data::Hub::in_memory().unwrap());
            let bots = BotStore::new(hub.clone(), dir.path().join("bots"), dir.path().join("trash"));
            let new = NewBot { name: "Keeper".into(), ..NewBot::default() };
            let thread = ar_store::threads::new_thread_id(now_millis());
            let bot = bots.create(&new, AgentKind::Claude, thread, now()).unwrap();
            let home = bots.home(&bot.id);
            let claude = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-claude.py");
            let runner = cx.update(|cx| {
                let app = SharedContext {
                    agents: vec![DetectedAgent { kind: AgentKind::Claude, path: claude, version: None }],
                    catalog: cx.new(|_| Catalog::default()),
                    app_socket: None,
                    app_requests: None,
                    store: ThreadStore::new(dir.path().join("threads")),
                    policies: PolicyStore::new(hub),
                    reviews: cx.new(PullRequests::new),
                };
                let folder = cx.new(|cx| Folder::new(&home, cx));
                let link = BotLink { store: bots.clone(), id: bot.id.clone() };
                let mut init = ThreadInit { bot: Some(link), ..ThreadInit::new(bot.thread.clone()) };
                if let Some(text) = waiting {
                    let message = Queued {
                        id: message_id(),
                        text: text.to_owned(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                        origin: Origin::User,
                        cards: Vec::new(),
                        pauses: Vec::new(),
                    };
                    let enqueue = ThreadAction::Enqueue { repo: home.clone(), thread: bot.thread.clone(), message };
                    crate::data::database().apply(&ar_data::Actor::App, &enqueue).unwrap();
                    let meta = serde_json::json!({
                        "id": bot.thread, "agent": AgentKind::Claude, "title": "Keeper", "created": 0, "updated": 0,
                    });
                    init.meta = Some(serde_json::from_value(meta).unwrap());
                }
                cx.new(|cx| ThreadRunner::new(app, home.clone(), init, folder, ToolPolicy::default(), cx))
            });
            Self { cx, runner, bots, _dir: dir }
        }

        fn read<R>(&self, read: impl FnOnce(&ThreadRunner) -> R) -> R {
            self.runner.read_with(&self.cx, |runner, _| read(runner))
        }

        fn update<R>(&mut self, update: impl FnOnce(&mut ThreadRunner, &mut Context<ThreadRunner>) -> R) -> R {
            self.runner.update(&mut self.cx, update)
        }

        fn send(&mut self, text: &str) {
            assert!(self.update(|runner, cx| runner.send_user(text.to_owned(), Vec::new(), Vec::new(), cx)));
        }

        /// Follows the session until `done`, which `what` names.
        #[track_caller]
        fn wait(&mut self, what: &str, done: impl Fn(&ThreadRunner) -> bool) {
            let (send, receive) = async_channel::bounded(1);
            let _changes = self.cx.update(|cx| {
                let send = send.clone();
                cx.observe(&self.runner, move |_, _| {
                    let _ = send.try_send(());
                })
            });
            let executor = self.cx.executor();
            let deadline = executor.timer(Duration::from_secs(30));
            let _timeout = executor.spawn(async move {
                deadline.await;
                send.close();
            });
            // The fake CLI runs outside GPUI's executor and wakes it with its next event.
            executor.allow_parking();
            let reached = self.cx.foreground_executor().block_test(async {
                while !self.read(&done) {
                    if receive.recv().await.is_err() {
                        return false;
                    }
                }
                true
            });
            executor.forbid_parking();
            assert!(reached, "waited too long for {what}: {:#?}", self.read(|runner| runner.transcript.items.clone()));
        }

        /// The conversation, a line an item: who, and what they said.
        fn lines(&self) -> Vec<String> {
            self.read(|runner| {
                let line = |item: &Item| match item {
                    Item::User { text, origin, .. } => format!("{origin:?}: {text}"),
                    Item::Agent { text, .. } => format!("Agent: {text}"),
                    Item::FreshSession { continued: Some(continued), .. } => continued.label(),
                    Item::FreshSession { bot, handoff, .. } => format!("Fresh session of {bot}: {handoff:?}"),
                    Item::Notice { text } => format!("Notice: {text}"),
                    Item::Error { text, .. } => format!("Error: {text}"),
                    Item::Tool(_) | Item::Thinking { .. } | Item::Compacted { .. } => "Other".to_owned(),
                };
                runner.transcript.items.iter().map(line).collect()
            })
        }

        fn session_id(&self) -> Option<String> {
            self.read(|runner| runner.transcript.session_id.clone())
        }
    }

    #[test]
    fn a_bot_moves_to_the_apps_own_agent_and_back() {
        let hub = |bench: &mut Bench| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-hub.py");
            let agent = DetectedAgent { kind: AgentKind::Hub, path, version: None };
            let claude = bench.read(|runner| runner.agents[0].clone());
            bench.update(|runner, _| runner.know_agents(&[claude, agent]));
        };
        let onto = |kind, model: Option<&str>| ContinueWith {
            agent: kind,
            model: model.map(str::to_owned),
            effort: None,
            reason: None,
        };

        let mut bench = Bench::new();
        hub(&mut bench);
        bench.send("whoami");
        bench.wait("the bot's reply", |runner| answered(runner, "I am"));
        bench.update(|runner, cx| runner.continue_with(&onto(AgentKind::Hub, None), None, None, cx)).unwrap();
        assert_eq!(bench.read(ThreadRunner::agent_kind), Some(AgentKind::Hub));

        // One on Hub from its start takes another model, and switches away.
        let mut bench = Bench::new();
        hub(&mut bench);
        bench.update(|runner, _| runner.choose(AgentKind::Hub, None, None));
        bench.send("hello");
        bench.wait("Hub's reply", |runner| answered(runner, "OK: hello"));
        // It's given who it is apart from what every turn is told.
        let log = bench.bots.home(&bench.bots.list()[0].id).join("hub-prompts.jsonl");
        let log = std::fs::read_to_string(log).unwrap();
        let prompt: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
        assert!(prompt["bot"].as_str().unwrap().starts_with("You are Keeper"), "{prompt}");
        assert!(!prompt["system"].as_str().unwrap().contains("You are Keeper"), "{prompt}");
        let small = onto(AgentKind::Hub, Some("fake/small"));
        bench.update(|runner, cx| runner.continue_with(&small, None, None, cx)).unwrap();
        let claude = onto(AgentKind::Claude, None);
        bench.update(|runner, cx| runner.continue_with(&claude, None, None, cx)).unwrap();
        assert_eq!(bench.read(ThreadRunner::agent_kind), Some(AgentKind::Claude));
    }

    #[test]
    fn a_bot_moves_with_what_waited_its_conversation_and_its_last_handoff() {
        let mut bench = Bench::new();
        bench.send("hello");
        bench.wait("the bot's reply", |runner| answered(runner, "OK: hello"));
        // As the move leaves it: the bot is Hub's, its thread not yet, and Claude Code is off.
        let mut bot = bench.bots.list()[0].clone();
        (bot.agent, bot.model) = (AgentKind::Hub, Some("claude-code/default".into()));
        bench.bots.save(&bot).unwrap();
        bench.bots.set_checkpoint(&bot.id, "Waiting on the index.").unwrap();
        let hub = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-hub.py");
        bench.update(|runner, _| {
            runner.stop_listening();
            runner.session = None;
            runner.delivery.ended();
            runner.agents = vec![
                DetectedAgent::missing(AgentKind::Claude),
                DetectedAgent { kind: AgentKind::Hub, path: hub, version: None },
            ];
        });
        TEST_PERMISSION_MODE.set(Some(PermissionMode::FullAccess));
        let runner = bench.runner.clone();
        let _passes = bench.cx.update(|cx| {
            cx.subscribe(&runner, |runner, _: &PassOn, cx| {
                runner.update(cx, |runner, cx| {
                    if let Some(to) = runner.take_over(cx) {
                        runner.continue_with(&to.unwrap(), None, None, cx).unwrap();
                    }
                });
            })
        });
        bench.update(|runner, cx| runner.deliver("check the mail".into(), Origin::App, cx));
        bench.wait("the message's reply", |runner| {
            let heard = |item: &Item| matches!(item, Item::User { text, .. } if text == "check the mail");
            runner.transcript.items.iter().any(heard) && answered(runner, "check the mail")
        });
        let log = std::fs::read_to_string(bench.bots.home(&bot.id).join("hub-prompts.jsonl")).unwrap();
        let prompts: Vec<serde_json::Value> = log.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let first = prompts[0]["text"].as_str().unwrap();
        assert!(first.contains(ar_agents::handoff::CONTINUATION) && first.contains("User: hello"), "{first}");
        let who = prompts[0]["bot"].as_str().unwrap();
        assert!(who.starts_with("You are Keeper") && who.contains("Waiting on the index."), "{who}");
        // The app's own move is nothing to tell the user of.
        assert!(first.contains("reply with NO_REPLY") && first.contains("thread_read"), "{first}");
        assert!(prompts[1]["text"].as_str().unwrap().ends_with("check the mail"), "{}", prompts[1]);
        let bot = bench.bots.get(&bot.id).unwrap();
        assert_eq!((bot.agent, bot.model.as_deref()), (AgentKind::Hub, Some("claude-code/default")));
    }

    #[test]
    fn a_bot_on_the_apps_own_agent_hands_over_in_place() {
        let mut bench = Bench::new();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-hub.py");
        let claude = bench.read(|runner| runner.agents[0].clone());
        let hub = DetectedAgent { kind: AgentKind::Hub, path, version: None };
        bench.update(|runner, _| {
            runner.know_agents(&[claude, hub]);
            runner.choose(AgentKind::Hub, None, None);
        });
        let id = bench.bots.list()[0].id.clone();
        let home = bench.bots.home(&id);
        let logged = |name: &str| -> Vec<serde_json::Value> {
            let log = std::fs::read_to_string(home.join(name)).unwrap_or_default();
            log.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
        };
        bench.send("hello");
        bench.wait("the reply", |runner| answered(runner, "OK: hello"));
        std::fs::write(bench.bots.memory_dir(&id).join("MEMORY.md"), "The index matters.").unwrap();
        // A week later, it's due: its age counts again once it has handed over.
        let mut bot = bench.bots.get(&id).unwrap();
        bot.session_started = Some(now() - ar_store::bots::ROLLOVER_AGE);
        bench.bots.save(&bot).unwrap();
        bench.send("fills the context");
        bench.wait("the reply", |runner| answered(runner, "OK: fills the context"));

        let prompts = logged("hub-prompts.jsonl");
        assert_eq!(prompts[0]["handoff"], serde_json::json!(false));
        assert_eq!(prompts[1]["handoff"], serde_json::json!(true));
        assert_eq!(bench.bots.checkpoint(&id).as_deref(), Some("Carry on: watch the index."));
        assert!(bench.bots.get(&id).unwrap().session_started.unwrap() >= now() - 60);
        let done = &logged("hub-handoffs.jsonl")[0];
        let summary = done["summary"].as_str().unwrap();
        assert!(summary.ends_with("Carry on: watch the index."), "{summary}");
        let prompt = done["prompt"].as_str().unwrap();
        assert!(prompt.contains("The index matters.") && !prompt.contains("Carry on"), "{prompt}");
        // Nothing of it shows, and the conversation goes on as it was.
        let lines = bench.lines();
        assert_eq!(
            lines,
            ["User: hello", "Agent: OK: hello", "User: fills the context", "Agent: OK: fills the context"]
        );
    }

    #[test]
    fn a_bot_on_the_apps_own_agent_takes_messages_mid_turn_and_waits_out_a_limit() {
        let mut bench = Bench::new();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-hub.py");
        let claude = bench.read(|runner| runner.agents[0].clone());
        let hub = DetectedAgent { kind: AgentKind::Hub, path, version: None };
        bench.update(|runner, _| {
            runner.know_agents(&[claude, hub]);
            runner.choose(AgentKind::Hub, None, None);
        });
        bench.send("take what comes");
        let working = |item: &Item| matches!(item, Item::Agent { text, .. } if text.contains("Working on it"));
        bench.wait("the turn", |runner| runner.transcript.items.iter().any(working));
        bench.update(|runner, cx| runner.queue_user("and this".into(), Vec::new(), Vec::new(), cx));
        bench.wait("the message taken in", |runner| answered(runner, "Took: and this") && !runner.is_busy());

        bench.send("hit the limit");
        bench.wait("the pause", |runner| runner.pause().is_some() && !runner.is_busy());
        let notice = BotNotice {
            group: "command: p1".into(),
            origin: Origin::App,
            card: MessageCard { title: "p1 ended".into(), text: "Exited (0)".into(), source: None },
            kind: NoticeKind::Message("The build ended.".into()),
        };
        bench.update(|runner, cx| runner.queue_bot_notice(notice, cx));
        assert!(!bench.lines().iter().any(|line| line.contains("The build ended.")));
        bench.update(|runner, cx| {
            let pause = runner.pause.as_mut().unwrap();
            pause.since -= 4 * 3600;
            pause.until = Some(now() - 60);
            runner.check_pause(cx);
        });
        let told = |runner: &ThreadRunner| {
            runner
                .transcript
                .items
                .iter()
                .any(|item| matches!(item, Item::Agent { text, .. } if text.contains("The build ended.")))
        };
        bench.wait("the update after the reset", |runner| runner.pause().is_none() && told(runner));
    }

    /// Moves the bot to the stand-in of Agent Hub's own agent, and has it run `command` in a turn.
    fn running_on_hub(command: &str) -> Bench {
        let mut bench = Bench::new();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-hub.py");
        let claude = bench.read(|runner| runner.agents[0].clone());
        let hub = DetectedAgent { kind: AgentKind::Hub, path, version: None };
        bench.update(|runner, _| {
            runner.know_agents(&[claude, hub]);
            runner.choose(AgentKind::Hub, None, None);
        });
        let asked = serde_json::json!({
            "command": command, "folder": std::env::temp_dir(), "shell": ["sh", "-c"], "env": {"PI_MODEL": "echo"},
        });
        bench.send(&format!("call bash_run {asked}"));
        bench
    }

    /// The bot's commands as recorded.
    fn recorded(bench: &Bench) -> Vec<Process> {
        let thread = bench.read(|runner| runner.id().to_owned());
        crate::data::database().read(|read| processes::of_thread(read, &thread)).unwrap()
    }

    /// Waits until something outside the app has happened.
    #[track_caller]
    fn until(bench: &mut Bench, what: &str, done: impl Fn(&Bench) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(bench) {
            assert!(Instant::now() < deadline, "waited too long for {what}: {:#?}", bench.lines());
            bench.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn waits(bench: &mut Bench, count: usize) {
        until(bench, "the command", |bench| bench.read(|runner| runner.commands.waiting()) == count);
    }

    fn pass(bench: &mut Bench, seconds: u64) {
        bench.cx.executor().advance_clock(Duration::from_secs(seconds));
        bench.cx.run_until_parked();
    }

    #[test]
    fn a_bots_quick_command_is_answered_and_leaves_nothing() {
        let mut bench = running_on_hub("echo $PI_MODEL; exit 3");
        bench.wait("the result", |runner| answered(runner, "\"code\":3"));
        assert!(bench.lines().last().unwrap().contains("\"bytes\":5"), "{:?}", bench.lines());
        assert_eq!(recorded(&bench), Vec::new());
        assert!(bench.read(|runner| !runner.awaits_command && runner.app_calls.is_empty()));
    }

    #[test]
    fn a_bots_command_makes_way_once_a_message_waits_and_it_has_run_for_a_moment() {
        let mut bench = running_on_hub("echo first; until test -e \"$HOME/never\"; do sleep 0.05; done");
        waits(&mut bench, 1);
        bench.update(|runner, cx| runner.queue_user("still there?".into(), Vec::new(), Vec::new(), cx));
        assert_eq!(bench.read(|runner| runner.commands.waiting()), 1, "it may end in a moment");
        pass(&mut bench, 2);
        assert_eq!(bench.read(|runner| runner.commands.waiting()), 0);
        bench.wait("the answer", |runner| answered(runner, "OK: still there?"));
        assert!(bench.lines().iter().any(|line| line.contains("\"waiting\":true")), "{:?}", bench.lines());
        let [command] = &recorded(&bench)[..] else { panic!("one command") };
        assert!(!command.is_held() && command.status.is_live());
        assert!(bench.read(|runner| runner.in_background() && !runner.is_busy()));
        // It goes on, and its end is there to be told of.
        ar_pty::run::kill(&command.id);
        until(&mut bench, "its end", |bench| recorded(bench)[0].notice);
        assert_eq!(recorded(&bench)[0].exit_code, Some(137));
    }

    #[test]
    fn a_bots_shown_command_makes_way_at_once_and_a_long_one_by_itself() {
        let mut bench = running_on_hub("sleep 60");
        waits(&mut bench, 1);
        pass(&mut bench, 10);
        assert!(recorded(&bench)[0].is_held(), "it shows, and the turn waits on it");
        bench.update(|runner, cx| runner.queue_user("still there?".into(), Vec::new(), Vec::new(), cx));
        assert_eq!(bench.read(|runner| runner.commands.waiting()), 0);
        ar_pty::run::kill(&recorded(&bench)[0].id);

        let mut bench = running_on_hub("sleep 60");
        waits(&mut bench, 1);
        pass(&mut bench, 2);
        pass(&mut bench, 117);
        assert_eq!(bench.read(|runner| runner.commands.waiting()), 1);
        pass(&mut bench, 1);
        bench.wait("the turn's end", |runner| answered(runner, "\"waiting\":false"));
        ar_pty::run::kill(&recorded(&bench)[0].id);
    }

    #[test]
    fn a_stop_ends_the_command_the_bot_waits_on_and_not_one_that_made_way() {
        let mut bench = running_on_hub("sleep 60");
        waits(&mut bench, 1);
        pass(&mut bench, 2);
        let id = recorded(&bench)[0].id.clone();
        bench.update(ThreadRunner::stop);
        until(&mut bench, "its end", |bench| !recorded(bench)[0].status.is_live());
        assert!(ar_pty::run::running(&id).is_none() && !recorded(&bench)[0].notice);
        bench.wait("the turn's end", |runner| !runner.is_busy());

        bench.send(&format!(
            "call bash_run {}",
            serde_json::json!({"command": "sleep 60", "folder": "/", "shell": [], "env": {}})
        ));
        waits(&mut bench, 1);
        pass(&mut bench, 2);
        bench.update(|runner, cx| runner.queue_user("busy until stopped".into(), Vec::new(), Vec::new(), cx));
        bench.wait("the message taken in", |runner| {
            runner.transcript.items.iter().any(|item| matches!(item, Item::Agent { text, .. } if text == "Working."))
        });
        bench.update(ThreadRunner::stop);
        bench.wait("the turn's end", |runner| !runner.is_busy());
        let managed = recorded(&bench)[1].clone();
        assert!(managed.status.is_live() && ar_pty::run::running(&managed.id).is_some());
        // The bot is stopped: a result waits for the user's next message, and goes behind it.
        bench.update(|runner, cx| runner.deliver("p2 ended".into(), Origin::Command, cx));
        assert!(bench.read(|runner| runner.is_held() && !runner.is_busy()));
        bench.send("go on");
        bench.wait("both", |runner| answered(runner, "OK: go on") && answered(runner, "OK: p2 ended"));
        ar_pty::run::kill(&managed.id);
    }

    #[test]
    fn a_message_that_waited_for_a_bot_starts_its_session_as_the_bot() {
        // The app opens the bot's thread with a message still waiting from its last run:
        // the session it starts at once is the bot's, with its role in what it's told.
        let mut bench = Bench::opened(Some("whoami"));
        bench.wait("the bot's reply", |runner| answered(runner, "I am"));
        assert_eq!(bench.lines(), ["User: whoami", "Agent: I am Keeper."]);
    }

    /// The agent's replies so far, in order.
    fn replies_of(bench: &Bench) -> Vec<String> {
        bench.read(|runner| {
            runner
                .transcript
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Agent { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        })
    }

    #[test]
    fn a_bots_unread_reply_comes_back_in_a_note_with_what_isnt_the_users() {
        let mut bench = Bench::new();
        bench.send("hello");
        bench.wait("the first reply", |runner| answered(runner, "OK: hello"));
        // The answer to the user stays, so an update after it needn't repeat it.
        bench.update(|runner, cx| runner.deliver("tick".into(), Origin::App, cx));
        bench.wait("the second reply", |runner| answered(runner, "OK: tick"));
        // The update after that one replaces it: the session is told, the chat isn't.
        bench.update(|runner, cx| runner.deliver("tock".into(), Origin::App, cx));
        bench.wait("the third reply", |runner| answered(runner, "hasn't answered"));
        let replies = replies_of(&bench);
        assert!(replies[2].contains("Your last update: OK: tick"), "{replies:?}");
        assert!(replies[2].ends_with("tock"), "{replies:?}");
        assert_eq!(bench.lines()[4], "App: tock");
        // The user's own message gets none, and its reply is the first of a new run.
        bench.send("thanks");
        bench.wait("the fourth reply", |runner| answered(runner, "OK: thanks"));
        assert!(!replies_of(&bench)[3].contains("hasn't answered"));
        bench.update(|runner, cx| runner.deliver("done".into(), Origin::Task, cx));
        bench.wait("the fifth reply", |runner| answered(runner, "OK: done"));
        assert!(!replies_of(&bench)[4].contains("hasn't answered"));
    }

    #[test]
    fn a_fresh_session_is_told_of_the_update_the_user_hasnt_answered() {
        let mut bench = Bench::new();
        bench.send("hello");
        bench.wait("the answer", |runner| answered(runner, "OK: hello"));
        bench.update(|runner, cx| runner.deliver("the cache fills".into(), Origin::App, cx));
        bench.wait("the fresh session's reply", |runner| answered(runner, "this is a fresh session"));
        let replies = replies_of(&bench);
        let last = replies.last().unwrap();
        assert!(last.contains("Your last update: OK: the cache fills"), "{replies:?}");
    }

    #[test]
    fn a_thread_that_isnt_a_bots_gets_no_note() {
        let mut bench = Bench::new();
        bench.send("hello");
        bench.wait("the first reply", |runner| answered(runner, "OK: hello"));
        bench.update(|runner, _| runner.bot = None);
        bench.update(|runner, cx| runner.deliver("tick".into(), Origin::App, cx));
        bench.wait("the second reply", |runner| answered(runner, "OK: tick"));
        assert!(!replies_of(&bench)[1].contains("hasn't answered"));
    }

    #[test]
    fn a_bot_ends_a_turn_without_a_reply_but_always_answers_the_user() {
        let mut bench = Bench::new();
        bench.send("hello");
        bench.wait("the first reply", |runner| answered(runner, "OK: hello"));
        bench.update(|runner, cx| runner.deliver("hush".into(), Origin::App, cx));
        bench.wait("the silent turn", |runner| answered(runner, "NO_REPLY"));
        assert!(bench.read(|runner| runner.quiet_end() && runner.last_reply().is_none()));
        // With only the answer since the user wrote, the bot is told that rather than given an update to replace.
        bench.update(|runner, cx| runner.deliver("tick".into(), Origin::Task, cx));
        bench.wait("the update", |runner| answered(runner, "OK: tick [You answered the user]"));
        assert!(!bench.read(ThreadRunner::quiet_end));
        // Words to the user before the word answer them.
        let asked = |line: &String| line.starts_with("App: Your turn ended");
        bench.send("hush");
        let ended = |runner: &ThreadRunner| {
            let quiet = |item: &&Item| matches!(item, Item::Agent { text, .. } if text == "NO_REPLY");
            !runner.is_busy() && runner.transcript.items.iter().filter(quiet).count() == 2
        };
        bench.wait("the turn's end", ended);
        assert!(!bench.lines().iter().any(asked), "{:#?}", bench.lines());
        assert!(!bench.read(|runner| runner.quiet_end() || runner.answer_owed));
        // With none, their message is asked about once, and then answered.
        bench.send("mute");
        bench.wait("the answer asked for", |runner| answered(runner, "OK: Your turn ended without a reply"));
        assert_eq!(bench.lines().iter().filter(|line| asked(line)).count(), 1, "{:#?}", bench.lines());
        assert!(!bench.read(|runner| runner.quiet_end() || runner.answer_owed));
    }

    /// Whether the agent replied to a message holding `text`, and is done.
    fn answered(runner: &ThreadRunner, text: &str) -> bool {
        let replied = |item: &Item| matches!(item, Item::Agent { text: reply, .. } if reply.contains(text));
        !runner.transcript.busy && runner.transcript.items.iter().any(replied)
    }

    #[test]
    fn a_bots_full_session_hands_over_to_a_fresh_one_out_of_sight() {
        let mut bench = Bench::new();
        bench.send("the cache fills gradually");
        bench.wait("the handoff to start", |runner| runner.activity() == Some(Activity::HandingOver));
        let first_session = bench.session_id().expect("the first session said its id");
        assert_eq!(bench.lines(), ["User: the cache fills gradually", "Agent: OK: the cache fills gradually"]);
        // The thread shows as working, but it isn't a turn to go on with after a restart.
        assert!(bench.read(|runner| runner.is_busy() && runner.state() == ThreadState::Idle));

        // What's sent meanwhile waits, without being held, for the fresh session.
        bench.update(|runner, cx| {
            runner.queue_user("and the tests?".into(), Vec::new(), Vec::new(), cx);
            runner.deliver("t1 (Index the docs) is done".into(), Origin::Task, cx);
        });
        let waiting: Vec<String> =
            bench.read(|runner| runner.waiting().into_iter().map(|queued| queued.text).collect());
        assert_eq!(waiting, ["and the tests?", "t1 (Index the docs) is done"]);
        assert!(!bench.read(ThreadRunner::is_held));

        bench.wait("the fresh session to answer what waited", |runner| answered(runner, "and the tests?"));
        let lines = bench.lines();
        // Neither the request nor the bot's reply to it is in the conversation: one mark is.
        assert!(
            !lines.iter().any(|line| line.contains("give way") || line == &format!("Agent: {HANDOFF}")),
            "{lines:#?}"
        );
        assert_eq!(lines[2], format!("Fresh session of Keeper: Some({HANDOFF:?})"));
        assert_eq!(lines.iter().filter(|line| line.starts_with("Fresh session")).count(), 1);
        assert!(!lines.iter().any(|line| line.starts_with("Notice") || line.starts_with("Error")), "{lines:#?}");
        // The fresh session is another one, and the handoff was its first message, not shown as one.
        let fresh_session = bench.session_id().expect("the fresh session said its id");
        assert_ne!(fresh_session, first_session);
        // All the bot said since the user wrote is its answer to them, which the handoff's turn is told.
        let first_reply = format!(
            "Agent: OK: {} [You answered the user]",
            handoff_prompt(HANDOFF).split_whitespace().collect::<Vec<_>>().join(" ")
        );
        assert_eq!(lines[3], first_reply);
        // What was sent during the handoff reached the fresh session, after the handoff.
        assert_eq!(lines[4..6], ["User: and the tests?", "Task: t1 (Index the docs) is done"], "{lines:#?}");
        assert_eq!(lines[6], "Agent: OK: and the tests? t1 (Index the docs) is done");
        assert_eq!(lines.len(), 7);
        assert!(bench.read(|runner| runner.waiting().is_empty() && !runner.is_held()));
        // The handoff is kept for a session that starts without one, and this one doesn't hand over again.
        let bot = bench.read(|runner| runner.bot.clone()).unwrap();
        assert_eq!(bench.bots.checkpoint(&bot.id).as_deref(), Some(HANDOFF));
        assert!(bot.session_started().is_some());
        assert!(bench.read(|runner| runner.activity().is_none() && runner.transcript.began_with_handoff()));
        // The fresh session can still look up what the one before was told, as thread_read gives it.
        let found = bench.read(|runner| {
            let read = ar_tools::conversation::Read { last: 10, before: None, query: Some("CACHE fills".into()) };
            ar_tools::conversation::read(&runner.transcript.items, &read, true)
        });
        assert!(found.starts_with("2 messages hold"), "{found}");
        assert!(found.contains(", earlier session] the cache fills gradually"), "{found}");
        let page = bench.read(|runner| {
            let read = ar_tools::conversation::Read { last: 10, before: None, query: None };
            ar_tools::conversation::read(&runner.transcript.items, &read, true)
        });
        assert!(page.contains("— Your session ended here at "), "{page}");
        assert!(page.contains("#3 [handoff to the fresh session, "), "{page}");
    }

    #[test]
    fn retry_runs_a_tickets_message_again_in_its_place_as_the_tickets() {
        let mut bench = Bench::new();
        bench.update(|runner, cx| {
            runner.bot = None;
            runner.set_task_party(Some(Participant::Operator), cx);
        });
        let card = MessageCard { title: "AH-1".into(), text: "Do the work".into(), source: None };
        bench.update(|runner, cx| runner.deliver_cards("an error".into(), Origin::Task, vec![card.clone()], cx));
        let failed = |runner: &ThreadRunner| runner.state() == ThreadState::Failed;
        bench.wait("the failure", failed);
        // In this run of the app, then as after a restart, when nothing sent is at hand.
        for _ in 0..2 {
            bench.update(ThreadRunner::retry);
            assert!(bench.read(ThreadRunner::is_busy));
            bench.wait("the next failure", failed);
            bench.update(|runner, _| runner.last_sent = None);
        }
        bench.read(|runner| {
            assert_eq!(*runner.participants(), Participants::started_by(Participant::Operator));
            let [Item::User { text, origin, cards, .. }, Item::Error { .. }] = &runner.transcript.items[..] else {
                panic!("{:#?}", runner.transcript.items)
            };
            assert_eq!((text.as_str(), *origin, cards), ("an error", Origin::Task, &vec![card]));
        });
    }

    #[test]
    fn retry_does_nothing_after_a_turn_that_went_through() {
        let mut bench = Bench::new();
        bench.send("hello");
        bench.wait("the reply", |runner| answered(runner, "OK: hello"));
        assert!(!bench.read(ThreadRunner::can_retry));
        bench.update(ThreadRunner::retry);
        assert!(!bench.read(ThreadRunner::is_busy));
        assert_eq!(bench.lines(), ["User: hello", "Agent: OK: hello"]);
    }

    /// The network goes, or comes back, for the bot on the stand-in of Agent Hub's own agent.
    fn offline(bench: &Bench, gone: bool) {
        let file = bench.bots.home(&bench.bots.list()[0].id).join("offline");
        if gone { std::fs::write(file, "").unwrap() } else { std::fs::remove_file(file).unwrap() }
    }

    #[test]
    fn a_bots_updates_wait_out_a_lost_network_and_go_once() {
        let mut bench = running_on_hub("true");
        bench.wait("the first turn", |runner| answered(runner, "\"code\":0"));
        offline(&bench, true);
        let failures = std::rc::Rc::new(std::cell::RefCell::new(0));
        let _events = bench.cx.update(|cx| {
            let failures = failures.clone();
            cx.subscribe(&bench.runner, move |_, event: &ThreadEvent, _| {
                *failures.borrow_mut() += usize::from(matches!(event, ThreadEvent::Failed { .. }));
            })
        });
        let notice = BotNotice {
            group: "AH-1".into(),
            origin: Origin::Task,
            card: MessageCard { title: "AH-1".into(), text: "The index is ready".into(), source: None },
            kind: NoticeKind::Comment,
        };
        // As their time comes.
        bench.update(|runner, cx| {
            runner.queue_bot_notice(notice, cx);
            let steps = runner.delivery.wake_notices(i64::MAX);
            runner.run(steps, cx);
        });
        let waits = |runner: &ThreadRunner| runner.state() == ThreadState::Retrying;
        bench.wait("the wait for the network", waits);
        let shown = "Task: Updates\n\nAH-1\n- The index is ready";
        for _ in 0..4 {
            assert_eq!(bench.lines().iter().filter(|line| *line == shown).count(), 1);
            bench.update(ThreadRunner::retry_now);
            bench.wait("the next wait", waits);
        }
        offline(&bench, false);
        bench.update(ThreadRunner::retry_now);
        bench.wait("the reply", |runner| answered(runner, "The index is ready"));
        assert_eq!(*failures.borrow(), 0);
        let lines = bench.lines();
        assert_eq!((lines.len(), lines[3].as_str()), (5, shown), "{lines:#?}");
        assert!(lines[4].starts_with("Agent: OK: "), "{lines:#?}");
        let log = std::fs::read_to_string(bench.bots.home(&bench.bots.list()[0].id).join("hub-prompts.jsonl")).unwrap();
        let last: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert!(!last["before"].to_string().contains("The index is ready"), "{last}");
    }

    /// What the agent of a bot's worker asks, waiting: its only request, and its item.
    fn asked(runner: &ThreadRunner) -> Option<(usize, String)> {
        let id = runner.transcript.requests().next()?.id.clone();
        Some((runner.transcript.asking(&id)?.0, id))
    }

    #[test]
    fn the_operator_only_reads_a_bots_thread_which_its_bot_decides_for() {
        let mut bench = Bench::new();
        let hubie = Participant::Bot("hubie".into());
        bench.update(|runner, cx| {
            runner.bot = None;
            runner.set_task_party(Some(hubie.clone()), cx);
            runner.deliver("ask permission".into(), Origin::Task, cx);
        });
        bench.wait("its request", |runner| asked(runner).is_some());
        let (index, id) = bench.read(asked).unwrap();
        assert!(bench.read(|runner| runner.asks_bot() && !runner.asks_operator()));
        assert_eq!(bench.read(|runner| runner.unrouted().len()), 1, "it went nowhere yet");
        bench.update(|runner, cx| runner.route(id.clone(), cx));
        assert!(bench.read(|runner| runner.unrouted().is_empty() && runner.asks_bot()));

        // Nothing the operator does from the app reaches it.
        let before = bench.lines();
        bench.update(|runner, cx| {
            assert!(!runner.send_user("hi".into(), Vec::new(), Vec::new(), cx));
            runner.queue_user("hi".into(), Vec::new(), Vec::new(), cx);
            runner.answer(index, true, cx);
            runner.answer_always(index, cx);
            runner.answer_prompt(index, &PromptAnswer::Answers(Vec::new()), cx);
            assert!(runner.rewind(0, cx).is_none());
            runner.retry(cx);
            runner.carry_on(cx);
            assert_eq!(runner.queued().len(), 0);
        });
        assert_eq!(bench.lines(), before);
        assert_eq!(bench.read(asked), Some((index, id.clone())), "it still waits on its bot");
        assert_eq!(bench.read(|runner| runner.participants().clone()), Participants::started_by(hubie.clone()));

        // Its bot decides, and the turn goes on.
        bench.update(|runner, cx| runner.decide(&id, &Decision::Permit { allow: true }, cx)).unwrap();
        bench.wait("the turn's end", |runner| !runner.transcript.busy);
        bench.update(ThreadRunner::mark_done);
        bench.update(ThreadRunner::reopen);
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Done);

        // Reassigned to the operator, it's theirs.
        bench.update(|runner, cx| runner.set_task_party(Some(Participant::Operator), cx));
        bench.update(ThreadRunner::reopen);
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        bench.send("hello");
        bench.wait("the reply", |runner| answered(runner, "OK: hello"));
    }

    #[test]
    fn a_request_asks_whoever_the_ticket_goes_to_and_a_bots_own_chat_stays_the_operators() {
        let mut bench = Bench::new();
        let (hubie, other) = (Participant::Bot("hubie".into()), Participant::Bot("other".into()));
        bench.send("ask permission");
        bench.wait("its request", |runner| asked(runner).is_some());
        // The bot works its ticket in its own chat: the operator is still asked there.
        let retold = bench.update(|runner, cx| runner.set_task_party(Some(hubie.clone()), cx));
        assert_eq!(retold.len(), 0);
        assert!(bench.read(|runner| runner.asks_operator() && runner.works_for().is_none()));

        // In a worker, each new assignee is told of what waits.
        bench.update(|runner, _| runner.bot = None);
        for (party, bot) in [(hubie, Some("hubie")), (other, Some("other")), (Participant::Operator, None)] {
            let retold = bench.update(|runner, cx| runner.set_task_party(Some(party.clone()), cx));
            assert_eq!(retold.len(), 1, "{party:?}");
            assert_eq!(bench.read(|runner| runner.works_for().map(str::to_owned)).as_deref(), bot);
            assert_eq!(bench.read(ThreadRunner::asks_operator), bot.is_none());
            // Closed, or no ticket any more: it stays whose it was.
            assert_eq!(bench.update(|runner, cx| runner.set_task_party(None, cx)).len(), 0);
            assert_eq!(bench.read(|runner| runner.works_for().map(str::to_owned)).as_deref(), bot);
        }
    }

    /// Has the thread's agent refused its turn for its usage limit, which
    /// resets in an hour, and the thread paused for it.
    fn hit_the_limit(bench: &mut Bench) {
        bench.send("hit the limit");
        bench.wait("the pause", |runner| runner.pause().is_some());
        let until = bench.read(|runner| runner.pause().and_then(|pause| pause.until)).expect("the reset time");
        assert!(until > now() + 3000, "{until}");
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Paused);
    }

    /// Whether the thread went on after the limit: the app's line, the agent's reply.
    fn went_on(runner: &ThreadRunner) -> bool {
        runner.pause().is_none() && answered(runner, "Back at it.")
    }

    #[test]
    fn a_pause_goes_on_within_a_tick_of_its_reset_even_after_the_machine_slept() {
        let mut bench = Bench::new();
        bench.update(|runner, _| runner.bot = None);
        hit_the_limit(&mut bench);
        // The machine sleeps past the reset: the wall clock moves on, the timers' clock doesn't.
        bench.update(|runner, _| {
            let pause = runner.pause.as_mut().unwrap();
            pause.since -= 4 * 3600;
            pause.until = Some(now() - 60);
        });
        bench.cx.executor().advance_clock(Duration::from_secs(LIMIT_TICK.unsigned_abs()));
        bench.wait("the thread to go on", went_on);
        let lines = bench.lines();
        assert_eq!(
            lines[lines.len() - 2..],
            [format!("App: {LIMIT_CONTINUE_MESSAGE}"), "Agent: Back at it.".to_owned()]
        );
        // The line says when it went on.
        let at = bench.read(|runner| match &runner.transcript.items[runner.transcript.items.len() - 2] {
            Item::User { text, origin, at, .. } => {
                assert_eq!(AppPrompt::of(text, *origin), Some(AppPrompt::LimitReset));
                *at
            }
            item => panic!("{item:?}"),
        });
        assert!(at.is_some_and(|at| (now() - at).abs() < 60), "{at:?}");
    }

    #[test]
    fn idle_threads_and_bots_clear_the_pause_without_sending_a_turn() {
        for bot in [false, true] {
            let mut bench = Bench::new();
            if !bot {
                bench.update(|runner, _| runner.bot = None);
            }
            bench.send("hello");
            bench.wait("the first reply", |runner| answered(runner, "OK: hello"));
            let before = bench.lines();
            bench.update(|runner, cx| {
                runner.pause_for_limit(Some(now() + 60), false, cx);
                runner.pause.as_mut().unwrap().until = Some(now() - LIMIT_GRACE);
                runner.check_pause(cx);
            });
            assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
            assert_eq!(bench.lines(), before);
            bench.send("real work");
            bench.wait("the next real reply", |runner| answered(runner, "OK: real work"));
            assert_eq!(&bench.lines()[before.len()..], ["User: real work", "Agent: OK: real work"]);
        }
    }

    #[test]
    fn three_threads_resume_oldest_first_thirty_seconds_apart() {
        let mut bench = Bench::new();
        let runners: Vec<_> = (0..3)
            .map(|_| {
                let runner = &bench.runner;
                bench.cx.update(|cx| {
                    let source = runner.read(cx);
                    let app = SharedContext {
                        agents: source.agents.clone(),
                        catalog: source.catalog.clone(),
                        app_socket: None,
                        app_requests: None,
                        store: source.store.clone(),
                        policies: source.policies.clone(),
                        reviews: source.reviews.clone(),
                    };
                    let cwd = source.cwd.clone();
                    let folder = source.folder.clone();
                    cx.new(|cx| {
                        let init = ThreadInit::new(message_id());
                        ThreadRunner::new(app, cwd, init, folder, ToolPolicy::default(), cx)
                    })
                })
            })
            .collect();
        let reset = now() - LIMIT_GRACE;
        // Arm in reverse order. The first runner to check must let the oldest start.
        for (index, runner) in [1_i64, 2, 3].into_iter().zip(&runners).rev() {
            runner.update(&mut bench.cx, |runner, cx| {
                runner.pause_for_limit(Some(now() + 60), true, cx);
                let pause = runner.pause.as_mut().unwrap();
                pause.since = reset + index - 30;
                pause.until = Some(reset);
            });
        }
        let resumed = |cx: &TestAppContext| {
            runners.iter().map(|runner| runner.read_with(cx, |runner, _| runner.pause().is_none())).collect::<Vec<_>>()
        };
        runners[2].update(&mut bench.cx, ThreadRunner::check_pause);
        bench.cx.run_until_parked();
        assert_eq!(resumed(&bench.cx), [true, false, false]);
        for expected in [[true, true, false], [true, true, true]] {
            let before = resumed(&bench.cx);
            bench.cx.executor().advance_clock(LIMIT_RESUME_SPACING.checked_sub(Duration::from_secs(1)).unwrap());
            assert_eq!(resumed(&bench.cx), before);
            bench.cx.executor().advance_clock(Duration::from_secs(1));
            assert_eq!(resumed(&bench.cx), expected);
        }
        for runner in runners {
            bench.runner = runner;
            bench.wait("one continuation to finish", went_on);
            assert_eq!(bench.lines().iter().filter(|line| line.contains(LIMIT_RESET_NOTE)).count(), 1);
        }
    }

    #[test]
    fn a_fresh_read_of_the_agents_usage_saying_it_takes_work_ends_a_pause() {
        let mut bench = Bench::new();
        bench.update(|runner, _| runner.bot = None);
        let book = bench.cx.update(|cx| {
            crate::data::use_hub(Arc::new(ar_data::Hub::in_memory().unwrap()), cx);
            UsageBook::init_without_connectors(cx)
        });
        hit_the_limit(&mut bench);
        // Pausing doesn't wait for the CLI's rejected usage report to reach the book.
        // Finish that write and its notifications before recording newer usage.
        bench.cx.run_until_parked();
        assert!(book.read_with(&bench.cx, |book, _| {
            book.status(Provider::Claude).is_some_and(|status| status.is_limited(now()))
        }));
        bench.update(|runner, _| runner.pause.as_mut().unwrap().since -= 60);
        // The agent's usage, read again, says it's no longer limited: an hour before the reset it gave.
        let update = UsageUpdate { limited: Some(false), ..Default::default() };
        book.update(&mut bench.cx, |book, cx| book.record(Provider::Claude, update, cx));
        // The usage observation alone clears the pause, without advancing the clock.
        bench.cx.run_until_parked();
        assert!(bench.read(|runner| runner.pause().is_none()), "fresh usage did not clear the pause");
        bench.wait("the thread to go on", went_on);
    }

    #[test]
    fn a_message_to_a_thread_paused_by_a_limit_since_gone_goes_at_once() {
        let mut bench = Bench::new();
        bench.update(|runner, _| runner.bot = None);
        hit_the_limit(&mut bench);
        // The reset has passed, and no tick has come since.
        bench.update(|runner, cx| {
            let pause = runner.pause.as_mut().unwrap();
            pause.since -= 4 * 3600;
            pause.until = Some(now() - 60);
            runner.deliver("Reply from thread x: the index is ready".into(), Origin::Thread, cx);
        });
        bench.wait("the message to reach the agent", |runner| answered(runner, "the index is ready"));
        let lines = bench.lines();
        assert!(lines.contains(&format!("App: {LIMIT_CONTINUE_MESSAGE}")), "{lines:#?}");
        assert!(bench.read(|runner| runner.pause().is_none() && runner.waiting().is_empty()));
    }

    #[test]
    fn a_bot_has_a_paused_thread_go_on_only_once_its_limit_is_gone() {
        let mut bench = Bench::new();
        bench.update(|runner, _| runner.bot = None);
        hit_the_limit(&mut bench);
        // Still limited: it says until when, and stays paused.
        let until = bench.read(|runner| runner.pause().and_then(|pause| pause.until));
        assert_eq!(bench.update(ThreadRunner::go_on_if_free), GoOn::Limited { until });
        let answer = GoOn::Limited { until }.answer(until.unwrap() - 2 * 3600 - 600).unwrap();
        assert!(answer.contains("resets at") && answer.contains("(in 2h 10m)"), "{answer}");
        assert!(bench.read(|runner| runner.pause().is_some()));
        // The reset has passed: it goes on, as with Resume now.
        bench.update(|runner, _| {
            let pause = runner.pause.as_mut().unwrap();
            pause.until = Some(now() - 1);
        });
        assert_eq!(bench.update(ThreadRunner::go_on_if_free), GoOn::WentOn);
        bench.wait("the thread to go on", went_on);
        assert_eq!(bench.update(ThreadRunner::go_on_if_free), GoOn::NotPaused);
    }

    #[test]
    fn a_message_to_a_thread_still_paused_by_a_limit_waits() {
        let mut bench = Bench::new();
        hit_the_limit(&mut bench);
        bench.update(|runner, cx| runner.deliver("Reply from thread x: noted".into(), Origin::Thread, cx));
        bench.cx.run_until_parked();
        assert!(bench.read(|runner| runner.pause().is_some() && runner.waiting().len() == 1));
    }

    #[test]
    fn a_paused_bot_receives_its_waiting_notice_batch_with_the_reset_note() {
        let mut bench = Bench::new();
        // What was refused wasn't the user's: it waits for the bot's next turn.
        bench.update(|runner, cx| runner.deliver("hit the limit".into(), Origin::App, cx));
        bench.wait("the pause", |runner| runner.pause().is_some() && !runner.is_busy());
        let before = bench.lines();
        let notices = ["The index is ready, count this notice", "The build is fixed"];
        bench.update(|runner, cx| {
            runner.deliver("The checker is ready".into(), Origin::Thread, cx);
            for text in notices {
                runner.queue_bot_notice(
                    BotNotice {
                        group: text.into(),
                        origin: Origin::Task,
                        card: MessageCard { title: "Worker update".into(), text: text.into(), source: None },
                        kind: NoticeKind::Comment,
                    },
                    cx,
                );
            }
        });
        bench.cx.run_until_parked();
        assert_eq!(bench.lines(), before);
        assert!(bench.read(|runner| {
            runner.pause().is_some()
                && !runner.is_busy()
                && runner.queued().is_empty()
                && runner.delivery.has_deliverable_notices()
                && !runner.delivery.has_ready_notices()
        }));
        // A reset makes the waiting batch eligible for the scheduled start,
        // even before its quiet-period timer expires.
        bench.update(|runner, cx| {
            let pause = runner.pause.as_mut().unwrap();
            pause.since -= 4 * 3600;
            pause.until = Some(now() - 60);
            runner.check_pause(cx);
        });
        bench.wait("the pending batch", |runner| runner.pause().is_none() && answered(runner, "Reset noted with:"));
        let lines = bench.lines();
        let after = &lines[before.len()..];
        assert_eq!(after.len(), 4, "{lines:#?}");
        assert_eq!(after[0], "Thread: The checker is ready");
        assert_eq!(after[1], "Agent: OK: The checker is ready");
        assert!(after[2].starts_with("Task: Updates"), "{lines:#?}");
        // With the note that the reply before it is replaced.
        assert!(after[3].starts_with("Agent: Reset noted with: The user hasn't answered"), "{lines:#?}");
        for notice in notices {
            assert!(after[2..].iter().all(|line| line.matches(notice).count() == 1), "{lines:#?}");
        }
        assert!(bench.read(|runner| runner.delivery.pending_notices().is_none()));
    }

    /// The limit that paused the thread has reset.
    fn reset(bench: &mut Bench) {
        bench.update(|runner, cx| {
            let pause = runner.pause.as_mut().unwrap();
            pause.since -= 4 * 3600;
            pause.until = Some(now() - 60);
            runner.check_pause(cx);
        });
    }

    #[test]
    fn a_bot_goes_back_to_the_users_message_a_limit_refused() {
        let mut bench = Bench::new();
        hit_the_limit(&mut bench);
        // As after a restart, which keeps the pause and not this.
        bench.update(|runner, _| runner.answer_owed = false);
        reset(&mut bench);
        bench.wait("the bot to go on", went_on);
        let lines = bench.lines();
        assert_eq!(
            lines[lines.len() - 2..],
            [format!("App: {LIMIT_CONTINUE_MESSAGE}"), "Agent: Back at it.".to_owned()]
        );
        // Answered, an update that's refused isn't gone back to.
        bench.update(|runner, cx| runner.deliver("hit the limit".into(), Origin::App, cx));
        bench.wait("the pause", |runner| runner.pause().is_some() && !runner.is_busy());
        let before = bench.lines();
        reset(&mut bench);
        bench.cx.run_until_parked();
        assert!(bench.read(|runner| runner.pause().is_none() && !runner.is_busy()));
        assert_eq!(bench.lines(), before);
    }

    /// The bot on the stand-in of Agent Hub's own agent, with an update waiting that goes along with
    /// the user's message `text`; and what each of its turns was given.
    fn sent_with_an_update(text: &str) -> (Bench, impl Fn() -> Vec<String> + use<>) {
        let mut bench = Bench::new();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-hub.py");
        let claude = bench.read(|runner| runner.agents[0].clone());
        let hub = DetectedAgent { kind: AgentKind::Hub, path, version: None };
        bench.update(|runner, _| {
            runner.know_agents(&[claude, hub]);
            runner.choose(AgentKind::Hub, None, None);
        });
        let notice = BotNotice {
            group: "AH-1".into(),
            origin: Origin::Task,
            card: MessageCard { title: "AH-1".into(), text: "The index is ready".into(), source: None },
            kind: NoticeKind::Comment,
        };
        bench.update(|runner, cx| runner.queue_bot_notice(notice, cx));
        bench.send(text);
        let log = bench.bots.home(&bench.bots.list()[0].id).join("hub-prompts.jsonl");
        let given = move || {
            let log = std::fs::read_to_string(&log).unwrap();
            let text = |line| serde_json::from_str::<serde_json::Value>(line).unwrap()["text"].as_str().unwrap().into();
            log.lines().map(text).collect()
        };
        (bench, given)
    }

    const ALONG: &str = "Agent Hub, not the user: updates\n\nAH-1\n- The index is ready";

    #[test]
    fn a_message_taken_back_leaves_its_updates_for_the_next() {
        let (mut bench, given) = sent_with_an_update("what is due");
        bench.wait("the reply", |runner| answered(runner, "OK: what is due"));
        assert_eq!(given(), [format!("what is due\n\n{ALONG}")]);
        let shown = "Task: Updates\n\nAH-1\n- The index is ready";
        assert_eq!(bench.lines()[..2], ["User: what is due", shown]);
        let taken = bench.update(|runner, cx| runner.rewind(0, cx)).unwrap();
        assert_eq!((taken.text.as_str(), bench.lines().len()), ("what is due", 0));
        assert!(bench.read(|runner| runner.delivery.has_deliverable_notices() && runner.notice_timer.is_some()));
        bench.send("what is due today");
        bench.wait("the next reply", |runner| answered(runner, "OK: what is due today"));
        assert_eq!(given()[1], format!("what is due today\n\n{ALONG}"));
        assert_eq!(bench.lines()[..2], ["User: what is due today", shown]);
    }

    #[test]
    fn a_message_tried_again_with_its_updates_is_given_once() {
        let (mut bench, given) = sent_with_an_update("lost and found");
        let ended = |runner: &ThreadRunner| !runner.transcript.busy && !runner.has_session();
        bench.wait("the end of its process", ended);
        bench.update(ThreadRunner::retry);
        bench.wait("the end of the next", ended);
        assert_eq!(given()[1], format!("lost and found\n\n{ALONG}"));
        let shown = "Task: Updates\n\nAH-1\n- The index is ready";
        assert_eq!(bench.lines()[..2], ["User: lost and found", shown]);
        assert_eq!(bench.lines().iter().filter(|line| *line == shown).count(), 1);
    }

    #[test]
    fn a_spend_limit_pauses_until_its_reset_and_shows_once() {
        let mut bench = Bench::new();
        bench.update(|runner, _| runner.bot = None);
        bench.send("spend limit");
        bench.wait("the pause", |runner| runner.pause().is_some() && !runner.is_busy());
        // Until the reset the limit gives (an hour away, as the stand-in has it).
        let until = bench.read(|runner| runner.pause().and_then(|pause| pause.until)).expect("the reset time");
        assert!((until - now() - 3600).abs() < 60, "{until}");
        let lines = bench.lines();
        assert_eq!(lines.len(), 2, "{lines:#?}");
        assert!(lines[1].starts_with("Error: You've hit your individual spend limit"), "{lines:#?}");
        // Going on before the reset is refused again: no other error, and no line saying it went on.
        bench.update(ThreadRunner::resume);
        assert!(bench.read(|runner| runner.pause().is_none()));
        bench.wait("the refusal", |runner| runner.pause().is_some() && !runner.is_busy());
        assert_eq!(bench.lines(), lines);
        assert_eq!(bench.read(|runner| runner.pause().and_then(|pause| pause.until)), Some(until));
    }

    #[test]
    fn a_handoff_that_fails_falls_back_to_a_fresh_session_from_memory() {
        let mut bench = Bench::new();
        bench.send("the cache fills badly");
        let fresh = |runner: &ThreadRunner| matches!(runner.transcript.items.last(), Some(Item::FreshSession { .. }));
        bench.wait("the fallback to a fresh session", fresh);
        let first_session = bench.read(|runner| {
            // Nothing to retry and nothing stopped: the old session is gone, quietly.
            assert!(!runner.is_busy() && !runner.has_session() && !runner.is_held());
            assert_eq!(runner.state(), ThreadState::Idle);
            runner.transcript.session_id.clone()
        });
        assert_eq!(first_session, None);
        assert_eq!(
            bench.lines(),
            ["User: the cache fills badly", "Agent: OK: the cache fills badly", "Fresh session of Keeper: None"]
        );
        // The next message starts the fresh session.
        bench.send("still there?");
        bench.wait("the fresh session's reply", |runner| answered(runner, "OK: still there?"));
        assert!(bench.session_id().is_some());
        assert_eq!(bench.lines().len(), 5);
    }

    #[test]
    fn stopping_a_handoff_keeps_the_session_without_a_notice() {
        let mut bench = Bench::new();
        bench.send("the cache fills until stopped");
        bench.wait("the handoff to start", |runner| runner.activity() == Some(Activity::HandingOver));
        let session = bench.session_id().expect("the first session said its id");
        bench.update(|runner, cx| {
            runner.queue_user("never mind".into(), Vec::new(), Vec::new(), cx);
            runner.stop(cx);
        });
        // The reply can be followed immediately by the next handoff, which waits for Stop too.
        bench.wait("the next handoff after the queued reply", |runner| {
            runner.activity() == Some(Activity::HandingOver) && runner.transcript.last_reply() == Some("OK: never mind")
        });
        // What waited goes to the session that stays; nothing says a turn was stopped.
        assert_eq!(bench.session_id(), Some(session));
        assert_eq!(
            bench.lines(),
            [
                "User: the cache fills until stopped",
                "Agent: OK: the cache fills until stopped",
                "User: never mind",
                "Agent: OK: never mind"
            ]
        );
    }
}

/// A thread run against the stand-ins for both agents (`scripts/fake-codex.py`
/// and `scripts/fake-claude.py`), carried on from one to the other. Each
/// answers the handoff with who it takes over from and what that agent said
/// last, which it leaves as it is.
#[cfg(all(test, unix))]
mod continue_tests {
    use std::time::{Duration, Instant};

    use gpui::TestAppContext;

    use super::*;

    struct Bench {
        cx: TestAppContext,
        runner: Entity<ThreadRunner>,
        catalog: Entity<Catalog>,
        /// Where the thread works.
        folder: PathBuf,
        repo: PathBuf,
        dir: tempfile::TempDir,
    }

    impl Bench {
        /// A thread of a repo on `first`, before its first message, which
        /// works in the repo's folder `inside` (the repo itself for "").
        fn new(first: AgentKind, inside: &str) -> Self {
            let cx = TestAppContext::single();
            let dir = tempfile::tempdir().unwrap();
            let hub = Arc::new(ar_data::Hub::in_memory().unwrap());
            // The settings are every test's: both agents are on in all of them.
            let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts");
            let repo = dir.path().join("demo");
            let works_in = repo.join(inside);
            std::fs::create_dir_all(&works_in).unwrap();
            let agents = vec![
                DetectedAgent { kind: AgentKind::Claude, path: scripts.join("fake-claude.py"), version: None },
                DetectedAgent { kind: AgentKind::Codex, path: scripts.join("fake-codex.py"), version: None },
                DetectedAgent { kind: AgentKind::Hub, path: scripts.join("fake-hub.py"), version: None },
            ];
            let active = agents.iter().position(|agent| agent.kind == first).unwrap();
            let (runner, catalog) = cx.update(|cx| {
                let catalog = cx.new(|_| Catalog::default());
                let app = SharedContext {
                    agents,
                    catalog: catalog.clone(),
                    app_socket: None,
                    app_requests: None,
                    store: ThreadStore::new(dir.path().join("threads")),
                    policies: PolicyStore::new(hub),
                    reviews: cx.new(PullRequests::new),
                };
                let folder = cx.new(|cx| Folder::new(&works_in, cx));
                let init = ThreadInit::new(ar_store::threads::new_thread_id(now_millis()));
                let runner = cx.new(|cx| ThreadRunner::new(app, repo.clone(), init, folder, ToolPolicy::default(), cx));
                runner.update(cx, |runner, _| runner.choose(runner.agents[active].kind, None, None));
                (runner, catalog)
            });
            Self { cx, runner, catalog, folder: works_in, repo, dir }
        }

        fn read<R>(&self, read: impl FnOnce(&ThreadRunner) -> R) -> R {
            self.runner.read_with(&self.cx, |runner, _| read(runner))
        }

        /// Loads the thread again as a restart does, with `agents` there to
        /// run it: `meta` as it was saved, or as it is now.
        fn reload(&mut self, meta: Option<ThreadMeta>, agents: Vec<DetectedAgent>) {
            let meta = meta.unwrap_or_else(|| self.meta());
            let (id, items) = self.read(|runner| (runner.id.clone(), runner.transcript.items.clone()));
            let (repo, folder) = (self.repo.clone(), self.folder.clone());
            let store = ThreadStore::new(self.dir.path().join("threads"));
            let catalog = self.catalog.clone();
            self.runner = self.cx.update(|cx| {
                let app = SharedContext {
                    agents,
                    catalog,
                    app_socket: None,
                    app_requests: None,
                    store,
                    policies: PolicyStore::new(Arc::new(ar_data::Hub::in_memory().unwrap())),
                    reviews: cx.new(PullRequests::new),
                };
                let folder = cx.new(|cx| Folder::new(&folder, cx));
                let init = ThreadInit { id, meta: Some(meta), items, offset: 0, bot: None, planner: false };
                let runner = cx.new(|cx| ThreadRunner::new(app, repo, init, folder, ToolPolicy::default(), cx));
                // As the workspace does.
                cx.subscribe(&runner, |runner, _: &PassOn, cx| {
                    runner.update(cx, |runner, cx| {
                        if let Some(to) = runner.take_over(cx) {
                            runner.continue_with(&to.unwrap(), None, None, cx).unwrap();
                        }
                    });
                })
                .detach();
                runner
            });
        }

        /// Loads the thread again with `gone`'s program missing, in `mode`.
        fn reload_without(&mut self, gone: AgentKind, mode: PermissionMode, meta: Option<ThreadMeta>) {
            TEST_PERMISSION_MODE.set(Some(mode));
            let agents = self.without(gone);
            self.reload(meta, agents);
            self.cx.run_until_parked();
        }

        fn deliver(&mut self, text: &str) {
            self.runner.update(&mut self.cx, |runner, cx| runner.deliver(text.to_owned(), Origin::Task, cx));
            self.cx.run_until_parked();
        }

        /// The thread as saved when the app stopped in the middle of its turn.
        fn cut_off(&self) -> ThreadMeta {
            ThreadMeta { state: ThreadState::Interrupted, resume_on_start: true, ..self.meta() }
        }

        /// The stand-ins there are, but for `gone`, whose program is missing.
        fn without(&self, gone: AgentKind) -> Vec<DetectedAgent> {
            let mut agents = self.read(|runner| runner.agents.clone());
            agents.retain(|agent| agent.kind != gone);
            agents.push(DetectedAgent::missing(gone));
            agents
        }

        fn meta(&self) -> ThreadMeta {
            self.runner.read_with(&self.cx, ThreadRunner::meta).unwrap()
        }

        fn send(&mut self, text: &str) {
            let sent = self
                .runner
                .update(&mut self.cx, |runner, cx| runner.send_user(text.to_owned(), Vec::new(), Vec::new(), cx));
            assert!(sent);
        }

        fn continue_with(&mut self, to: &ContinueWith, task: Option<&str>) -> Result<Continued, String> {
            self.runner.update(&mut self.cx, |runner, cx| runner.continue_with(to, task, None, cx))
        }

        /// Follows the session until `done`, which `what` names.
        #[track_caller]
        fn wait(&mut self, what: &str, done: impl Fn(&ThreadRunner) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                self.cx.run_until_parked();
                if self.read(&done) {
                    return;
                }
                let items = self.read(|runner| runner.transcript.items.clone());
                assert!(Instant::now() < deadline, "waited too long for {what}: {items:#?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// The conversation, a line an item: who, and what they said.
        fn lines(&self) -> Vec<String> {
            self.read(|runner| {
                let line = |item: &Item| match item {
                    Item::User { text, origin, .. } => format!("{origin:?}: {text}"),
                    Item::Agent { text, .. } => format!("Agent: {text}"),
                    Item::FreshSession { continued: Some(continued), .. } => continued.label(),
                    Item::Error { text, .. } => format!("Error: {text}"),
                    _ => "Other".to_owned(),
                };
                runner.transcript.items.iter().map(line).collect()
            })
        }

        fn session_id(&self) -> Option<String> {
            self.read(|runner| runner.transcript.session_id.clone())
        }

        /// What the agent that went on last was told, which the mark keeps.
        fn handoff(&self) -> String {
            self.read(|runner| {
                let handoff = runner.transcript.items.iter().rev().find_map(|item| match item {
                    Item::FreshSession { handoff, continued: Some(_), .. } => handoff.clone(),
                    _ => None,
                });
                handoff.expect("a handoff")
            })
        }
    }

    /// Whether the agent replied with `text`, and is done.
    fn answered(runner: &ThreadRunner, text: &str) -> bool {
        let replied = |item: &Item| matches!(item, Item::Agent { text: reply, .. } if reply.contains(text));
        !runner.transcript.busy && runner.transcript.items.iter().any(replied)
    }

    fn to(agent: AgentKind) -> ContinueWith {
        ContinueWith { agent, model: None, effort: None, reason: None }
    }

    /// The prompts Agent Hub's own agent was given in the bench's repo, with each one's process.
    fn prompts(bench: &Bench) -> Vec<(String, u64)> {
        let log = std::fs::read_to_string(bench.folder.join("hub-prompts.jsonl")).unwrap_or_default();
        log.lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .map(|prompt| (prompt["text"].as_str().unwrap().to_owned(), prompt["pid"].as_u64().unwrap()))
            .collect()
    }

    fn texts(bench: &Bench) -> Vec<String> {
        prompts(bench).into_iter().map(|(text, _)| text).collect()
    }

    /// Whether the turn has said something and still runs.
    fn working(runner: &ThreadRunner) -> bool {
        runner.transcript.busy && matches!(runner.transcript.items.last(), Some(Item::Agent { .. }))
    }

    #[test]
    fn a_limit_of_one_plan_holds_its_threads_and_no_others() {
        const GPT: &str = "openai-codex/gpt";
        const SONNET: &str = "claude-code/claude-sonnet-5-5";
        // The agent and model that hit the limit, with what does it; and one on the other plan.
        for (paused, says, other) in [
            ((AgentKind::Hub, Some(GPT)), "hit the limit", SONNET),
            ((AgentKind::Codex, None), "limit", SONNET),
            ((AgentKind::Hub, Some(SONNET)), "refused", GPT),
        ] {
            let mut bench = Bench::new(paused.0, "");
            let book = bench.cx.update(|cx| {
                crate::data::use_hub(Arc::new(ar_data::Hub::in_memory().unwrap()), cx);
                UsageBook::init_without_connectors(cx)
            });
            let (plan, free) = (paused.0.plan(paused.1).unwrap(), AgentKind::Hub.plan(Some(other)).unwrap());
            assert_ne!(plan, free);
            bench.runner.update(&mut bench.cx, |runner, _| runner.model_choice = paused.1.map(str::to_owned));
            bench.send(says);
            bench.wait("the pause", |runner| runner.pause().is_some_and(Pause::is_limit));
            bench.cx.run_until_parked();
            book.read_with(&bench.cx, |book, _| {
                assert!(book.status(plan).is_some_and(|status| status.is_limited(now())), "{paused:?}");
                assert!(!book.status(free).is_some_and(|status| status.is_limited(now())), "{paused:?}");
            });
            // The other plan taking work says nothing of this one.
            bench.runner.update(&mut bench.cx, |runner, _| runner.pause.as_mut().unwrap().since -= 60);
            let room = || UsageUpdate { complete: true, limited: Some(false), ..UsageUpdate::default() };
            book.update(&mut bench.cx, |book, cx| book.record(free, room(), cx));
            bench.cx.run_until_parked();
            assert!(bench.read(|runner| runner.pause().is_some()), "{free:?} ended {paused:?}'s pause");
            // A thread on the other plan runs meanwhile.
            let mut running = Bench::new(AgentKind::Hub, "");
            running.cx.update(|cx| {
                crate::data::use_hub(Arc::new(ar_data::Hub::in_memory().unwrap()), cx);
                let book = UsageBook::init_without_connectors(cx);
                let limited = UsageUpdate { limited: Some(true), limited_until: Some(now() + 3600), ..room() };
                book.update(cx, |book, cx| book.record(plan, limited, cx));
            });
            running.cx.run_until_parked();
            running.runner.update(&mut running.cx, |runner, _| runner.model_choice = Some(other.into()));
            running.send("go on");
            running.wait("the reply", |runner| answered(runner, "OK: go on"));
            assert!(running.read(|runner| runner.pause().is_none()));
            book.update(&mut bench.cx, |book, cx| book.record(plan, room(), cx));
            bench.cx.run_until_parked();
            bench.wait("the thread to go on", |runner| runner.pause().is_none() && !runner.transcript.busy);
        }
        // On a model of neither provider, there's no plan to wait for.
        assert_eq!(AgentKind::Hub.plan(Some("fake/echo")), None);
        assert_eq!(AgentKind::Hub.plan(None), Some(Provider::ChatGpt));
    }

    #[test]
    fn a_charge_to_usage_credits_keeps_the_apps_own_agent_off_claude_until_the_reset() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        let book = bench.cx.update(|cx| {
            crate::data::use_hub(Arc::new(ar_data::Hub::in_memory().unwrap()), cx);
            UsageBook::init_without_connectors(cx)
        });
        let claude = Some("claude-code/claude-sonnet-5-5".to_owned());
        bench.runner.update(&mut bench.cx, |runner, _| runner.model_choice.clone_from(&claude));
        bench.send("charged");
        bench.wait("the pause", |runner| runner.pause().is_some_and(Pause::is_limit));
        bench.cx.run_until_parked();
        let until = bench.read(|runner| runner.pause().unwrap().until.unwrap());
        assert!(until > now() + 3000);
        // Claude's record holds Hub off; Claude Code's own threads aren't limited by it.
        book.read_with(&bench.cx, |book, _| {
            assert_eq!(book.held_until(Provider::Claude), Some(until));
            assert!(!book.status(Provider::Claude).unwrap().is_limited(now()));
            assert_eq!(book.held_until(Provider::ChatGpt), None);
        });
        // A read saying there's room doesn't lift it, nor does asking to go on.
        bench.runner.update(&mut bench.cx, |runner, _| runner.pause.as_mut().unwrap().since -= 60);
        let free = UsageUpdate { limited: Some(false), ..UsageUpdate::default() };
        book.update(&mut bench.cx, |book, cx| book.record(Provider::Claude, free, cx));
        bench.cx.run_until_parked();
        let gone = bench.runner.update(&mut bench.cx, ThreadRunner::go_on_if_free);
        assert_eq!(gone, GoOn::Limited { until: Some(until) });
        // Another message starts no turn, as in any other of Hub's threads on Claude.
        let turns = prompts(&bench).len();
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.pause = None;
            runner.send_user("again".to_owned(), Vec::new(), Vec::new(), cx);
        });
        bench.cx.run_until_parked();
        assert_eq!(prompts(&bench).len(), turns);
        assert!(bench.read(|runner| runner.pause().is_some_and(Pause::is_limit) && !runner.has_session()));
        // GPT is another plan.
        bench.runner.update(&mut bench.cx, |runner, _| {
            runner.model_choice = Some("openai-codex/gpt".into());
            runner.pause = None;
        });
        bench.send("on GPT");
        bench.wait("the reply", |runner| answered(runner, "OK: on GPT"));
    }

    /// A Claude turn of Agent Hub's own agent that says `ends` only once GPT was
    /// picked for the thread's next turn, over, with the book it was recorded in.
    fn claude_turn_with_gpt_picked_meanwhile(ends: &str) -> (Bench, Entity<UsageBook>) {
        let mut bench = Bench::new(AgentKind::Hub, "");
        let book = bench.cx.update(|cx| {
            crate::data::use_hub(Arc::new(ar_data::Hub::in_memory().unwrap()), cx);
            // Claude's sign-in is about to expire: one of its turns goes at a time.
            crate::sign_in::SignInGate::set_source(cx, |kind| (kind == AgentKind::Claude).then(|| now() + 60));
            UsageBook::init_without_connectors(cx)
        });
        bench.runner.update(&mut bench.cx, |runner, _| {
            runner.model_choice = Some("claude-code/claude-sonnet-5-5".into());
        });
        bench.send(&format!("on go {ends}"));
        bench.wait("the turn", |runner| runner.transcript.busy && runner.transcript.model.is_some());
        bench.runner.update(&mut bench.cx, |runner, cx| runner.set_model("openai-codex/gpt", cx));
        std::fs::write(bench.folder.join("go"), "").unwrap();
        bench.wait("the turn's end", |runner| !runner.transcript.busy && !runner.has_session());
        bench.cx.run_until_parked();
        // GPT has nothing to wait for, and the gate the turn took is free again.
        assert!(bench.read(|runner| runner.pause().is_none()));
        assert!(!bench.cx.update(|cx| crate::sign_in::closed(AgentKind::Claude, cx)));
        (bench, book)
    }

    #[test]
    fn a_claude_turn_charged_after_gpt_was_picked_still_holds_claude() {
        let (mut bench, book) = claude_turn_with_gpt_picked_meanwhile("charged");
        book.read_with(&bench.cx, |book, _| {
            assert!(book.held_until(Provider::Claude).is_some());
            assert_eq!(book.held_until(Provider::ChatGpt), None);
        });
        let turns = prompts(&bench).len();
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.set_model("claude-code/claude-sonnet-5-5", cx);
            runner.send_user("again".to_owned(), Vec::new(), Vec::new(), cx);
        });
        bench.cx.run_until_parked();
        assert_eq!(prompts(&bench).len(), turns);
        assert!(bench.read(|runner| runner.pause().is_some_and(Pause::is_limit) && !runner.has_session()));
    }

    #[test]
    fn a_claude_turn_refused_after_gpt_was_picked_leaves_gpts_usage_alone() {
        let (bench, book) = claude_turn_with_gpt_picked_meanwhile("refused");
        book.read_with(&bench.cx, |book, _| {
            assert!(book.status(Provider::Claude).is_some_and(|status| status.is_limited(now())));
            assert!(book.status(Provider::ChatGpt).is_none_or(|status| !status.is_limited(now())));
        });
    }

    #[test]
    fn a_thread_with_no_model_picked_is_held_off_claude_when_that_is_what_it_starts_on() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        let book = bench.cx.update(|cx| {
            crate::data::use_hub(Arc::new(ar_data::Hub::in_memory().unwrap()), cx);
            UsageBook::init_without_connectors(cx)
        });
        // Signed out of ChatGPT: the first model listed is Claude's, and it has no default.
        let sonnet = ModelOption {
            id: "claude-code/claude-sonnet-5-5".into(),
            model: None,
            name: "Claude Sonnet".into(),
            efforts: Vec::new(),
            detail: None,
        };
        bench.catalog.update(&mut bench.cx, |catalog, _| {
            catalog.models.insert(AgentKind::Hub, vec![sonnet]);
        });
        book.update(&mut bench.cx, |book, cx| book.hold(Provider::Claude, now() + 3600, cx));
        let sent = bench
            .runner
            .update(&mut bench.cx, |runner, cx| runner.send_user("hello".to_owned(), Vec::new(), Vec::new(), cx));
        bench.cx.run_until_parked();
        assert!(!sent, "the message stays to be sent");
        assert_eq!(texts(&bench), Vec::<String>::new());
        assert!(bench.read(|runner| runner.pause().is_some_and(Pause::is_limit) && !runner.has_session()));
    }

    #[test]
    fn a_turn_asking_for_a_token_is_answered() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("expired");
        bench.wait("the answer", |runner| answered(runner, "token_failed: Hub isn't signed in to ChatGPT"));
    }

    #[test]
    fn the_apps_own_agent_runs_each_turn_in_a_process_of_its_own() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        let mut sessions = Vec::new();
        for text in ["one", "two"] {
            bench.send(text);
            bench.wait("the reply", |runner| answered(runner, &format!("OK: {text}")));
            sessions.push(bench.session_id().expect("a session"));
            // The session ended with the turn, which isn't an interruption.
            assert!(bench.read(|runner| !runner.has_session() && !runner.is_interrupted() && !runner.is_busy()));
            assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        }
        assert_eq!(bench.lines(), ["User: one", "Agent: OK: one", "User: two", "Agent: OK: two"]);
        let prompts = prompts(&bench);
        assert_ne!(prompts[0].1, prompts[1].1);
        assert_eq!(sessions[0], sessions[1], "the conversation keeps its id");
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// The last start of Agent Hub's own agent in `folder`, as it was told.
    fn started_in(folder: &Path) -> serde_json::Value {
        let log = std::fs::read_to_string(folder.join("hub-prompts.jsonl")).unwrap();
        serde_json::from_str(log.lines().last().unwrap()).unwrap()
    }

    #[test]
    fn the_apps_own_agent_works_in_a_worktree_the_app_makes() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        git(&bench.folder, &["init", "-q", "-b", "main"]);
        git(&bench.folder, &["commit", "-q", "--allow-empty", "-m", "a"]);
        let moved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let heard = moved.clone();
        bench.cx.update(|cx| {
            cx.subscribe(&bench.runner, move |_, MoveWorkspace(folder): &MoveWorkspace, _| {
                heard.borrow_mut().push(folder.clone());
            })
            .detach();
        });
        bench.runner.update(&mut bench.cx, |runner, _| runner.in_worktree = true);
        bench.send("Fix the login");
        bench.wait("the reply", |runner| answered(runner, "OK: Fix the login"));
        let tree = bench.meta().session_folder.expect("its worktree is kept with the thread");
        let name = tree.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(tree.ends_with(Path::new(".agent-hub/worktrees").join(&name)) && name.starts_with("fix-the-login-"));
        assert_eq!(*moved.borrow(), [Some(tree.clone())], "the thread's workspace follows");
        // It starts there, knowing where it is, and nothing ran in the main checkout.
        let started = started_in(&tree);
        assert_eq!(Path::new(started["cwd"].as_str().unwrap()).canonicalize().unwrap(), tree.canonicalize().unwrap());
        let system = started["system"].as_str().unwrap();
        assert!(
            system.contains("a git worktree of") && system.contains(&format!("on the branch hub-{name}")),
            "{system}"
        );
        assert!(!bench.folder.join("hub-prompts.jsonl").exists());
        // The next turn is in the same one.
        bench.send("two");
        bench.wait("the next reply", |runner| answered(runner, "OK: two"));
        assert_eq!(started_in(&tree)["text"], "two");
        assert_eq!(std::fs::read_dir(tree.parent().unwrap()).unwrap().count(), 1);
        // Gone, the thread says so rather than going on in the main checkout.
        std::fs::remove_dir_all(&tree).unwrap();
        bench.runner.update(&mut bench.cx, |runner, cx| runner.send_user("three".into(), Vec::new(), Vec::new(), cx));
        bench.wait("the error", |runner| {
            matches!(runner.transcript.items.last(), Some(Item::Error { text, .. }) if text.contains("is gone"))
        });
        assert!(!bench.folder.join("hub-prompts.jsonl").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_apps_own_agent_calls_the_users_mcp_servers_over_the_threads_own_connection() {
        use ar_store::mcp::{Health, McpServer, McpTool, PROBE_CONNECTOR, Probed, Transport};

        let mut bench = Bench::new(AgentKind::Hub, "");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-mcp.py");
        let log = bench.folder.join("mcp.log");
        let server = McpServer {
            id: "runner-notes".into(),
            name: "notes".into(),
            transport: Transport::Stdio {
                command: "python3".into(),
                args: [script.display().to_string(), "--actions".into(), "--log".into(), log.display().to_string()]
                    .into(),
                env: Vec::new(),
                cwd: None,
            },
            enabled: true,
            shared: false,
            created: 1,
            imported_from: None,
        };
        let listed = ["add_note", "list_notes", "slow"].map(|name| McpTool {
            name: name.into(),
            description: "Does it.".into(),
            schema: serde_json::json!({"type": "object"}),
        });
        let probed = Probed { health: Health::Connected, tools: 3, listed: listed.into(), error: None };
        bench.cx.update(|cx| {
            let hub = Arc::new(ar_data::Hub::in_memory().unwrap());
            hub.apply(&ar_data::Actor::Operator, &McpAction::Save { server: server.clone() }).unwrap();
            let probe = ar_data::Actor::Connector { name: PROBE_CONNECTOR.into() };
            hub.apply(&probe, &McpAction::Probed { server: server.id.clone(), asked: 1, probed }).unwrap();
            crate::data::use_hub(hub, cx);
        });
        bench.send(r#"call mcp__notes__add_note {"text":"milk"}"#);
        bench.wait("the note", |runner| answered(runner, "Heard: Noted in notes: milk."));
        // The server is named in what the turn knows, its tools are there to search, and it
        // was started in the thread's folder, which holds the log it writes.
        let started = started_in(&bench.folder);
        let system = started["system"].as_str().unwrap();
        assert!(system.contains("MCP servers (notes) have tools too"), "{system}");
        assert!(started["tools"].as_array().unwrap().iter().any(|tool| tool == "mcp__notes__add_note"), "{started}");
        // What it holds is there at the next turn, a process of the agent's later.
        bench.send("call mcp__notes__list_notes {}");
        bench.wait("the notes", |runner| answered(runner, "Heard: milk"));

        // A stop gives up on the call, and the server is told.
        bench.send(r#"call mcp__notes__slow {"seconds":30}"#);
        bench.wait("the call", |runner| runner.app_calls.len() == 1);
        std::thread::sleep(Duration::from_millis(500));
        bench.runner.update(&mut bench.cx, ThreadRunner::stop);
        bench.wait("the stop", |runner| runner.app_calls.is_empty() && !runner.is_busy());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !std::fs::read_to_string(&log).unwrap_or_default().contains("cancelled") {
            assert!(Instant::now() < deadline, "the server wasn't told");
            std::thread::sleep(Duration::from_millis(20));
        }
        crate::mcp::close_thread(&bench.read(|runner| runner.id.clone()));
    }

    #[test]
    fn an_installed_agent_keeps_its_own_prompt_and_a_bots_gets_only_what_makes_it_that_bot() {
        let context = || "where it works, cards, tools".to_owned();
        for kind in [AgentKind::Claude, AgentKind::Codex] {
            assert_eq!(added_prompt(kind, None, || unreachable!()), None);
            // What the agent itself was started with.
            let mut bench = Bench::new(kind, "");
            bench.send("whichsetup");
            bench.wait("the setup", |runner| answered(runner, "prompt: its own."));
        }
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(ar_data::Hub::in_memory().unwrap());
        let store = BotStore::new(hub, dir.path().join("bots"), dir.path().join("trash"));
        let new = ar_store::bots::NewBot { name: "Keeper".into(), ..Default::default() };
        let id = store.create(&new, AgentKind::Claude, "t1".into(), 0).unwrap().id;
        let bot = BotLink { store, id }.prompt(false).unwrap();
        assert_eq!(
            added_prompt(AgentKind::Claude, Some(&bot), || unreachable!()),
            Some(format!("{bot}\n\n{BOT_COMMANDS}"))
        );
        assert_eq!(added_prompt(AgentKind::Codex, Some(&bot), || unreachable!()), Some(bot.clone()));
        for app in ["running inside Agent Hub", "## Working in a repo", "agent-hub-cards", "scratch pad"] {
            assert!(!bot.contains(app), "{app}");
        }
        // Hub is told of the app, and of the bot apart from that.
        for bot in [None, Some(bot.as_str())] {
            assert_eq!(added_prompt(AgentKind::Hub, bot, context), Some(context()));
        }
    }

    #[test]
    fn a_worktree_that_cant_be_made_stops_the_thread() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.in_worktree = true;
            runner.send_user("Fix it".into(), Vec::new(), Vec::new(), cx)
        });
        bench.wait("the error", |runner| {
            let said = "Couldn't make a worktree for the thread";
            matches!(runner.transcript.items.last(), Some(Item::Error { text, .. }) if text.contains(said))
        });
        assert!(bench.read(|runner| !runner.has_session() && runner.in_worktree), "it's tried again next time");
        assert!(!bench.folder.join("hub-prompts.jsonl").exists(), "nothing ran in the repo");
    }

    /// Answers the app's requests as the workspace does: with the thread's folder, and tools
    /// starting with `task_`; it says which it was asked for.
    fn app_answers(bench: &mut Bench) -> std::sync::mpsc::Receiver<ipc::Request> {
        let (sender, requests) = async_channel::unbounded::<ipc::Incoming>();
        bench.runner.update(&mut bench.cx, |runner, _| runner.app_requests = Some(sender));
        let (asked, hear) = std::sync::mpsc::channel();
        let folder = bench.folder.clone();
        std::thread::spawn(move || {
            while let Ok((envelope, answer)) = requests.recv_blocking() {
                let response = match &envelope.request {
                    ipc::Request::Workspace { .. } => ipc::Response::Workspace { folder: folder.clone() },
                    ipc::Request::Task { tool, .. } if tool == "task_get" => {
                        ipc::Response::Text { text: "Fix it".into() }
                    }
                    _ => ipc::Response::Error { message: "Not yours".into() },
                };
                if !matches!(envelope.request, ipc::Request::Workspace { .. }) {
                    let _ = asked.send(envelope.request);
                }
                let _ = answer.send_blocking(response);
            }
        });
        hear
    }

    #[test]
    fn the_app_runs_its_tools_for_its_own_agent() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        let asked = app_answers(&mut bench);
        bench.send(r#"call mcp__agent-hub__task_get {"id": "AH-1"}"#);
        bench.wait("the tool's answer", |runner| answered(runner, "Heard: Fix it"));
        let thread = bench.read(|runner| runner.id().to_owned());
        let arguments = serde_json::json!({"id": "AH-1"});
        assert_eq!(asked.recv().unwrap(), ipc::Request::Task { thread, tool: "task_get".into(), arguments });
        let started = started_in(&bench.folder);
        assert!(started["system"].as_str().unwrap().ends_with(mcp::SEARCH_GUIDANCE));
        let tools = started["tools"].as_array().unwrap();
        assert!(tools.contains(&"mcp__agent-hub__pull_request_open".into()) && tools.contains(&"ask_user".into()));
        // What the app refuses, the agent hears.
        bench.send("call mcp__agent-hub__task_delete {}");
        bench.wait("the refusal", |runner| answered(runner, "Refused: Not yours"));
        // One its role doesn't have is refused without asking the app.
        bench.send("call mcp__agent-hub__automation_create {}");
        bench.wait("the refusal", |runner| answered(runner, "Refused: Agent Hub has no tool"));
        assert_eq!(asked.try_iter().count(), 1);
        assert!(bench.read(|runner| runner.app_calls.is_empty()));
    }

    #[test]
    fn an_agent_of_a_bots_ticket_isnt_given_the_tool_that_asks_for_a_review() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench
            .runner
            .update(&mut bench.cx, |runner, cx| runner.set_task_party(Some(Participant::Bot("hubie".into())), cx));
        // The ticket's message: the operator can't write in a bot's thread.
        bench.runner.update(&mut bench.cx, |runner, cx| runner.deliver("one".into(), Origin::Task, cx));
        bench.wait("the reply", |runner| answered(runner, "OK: one"));
        let tools = started_in(&bench.folder)["tools"].clone();
        assert!(!tools.as_array().unwrap().contains(&"mcp__agent-hub__pull_request_open".into()));
    }

    #[test]
    fn a_stop_while_the_app_runs_a_tool_ends_the_turn() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        // An app that takes the request and doesn't answer.
        let (sender, requests) = async_channel::unbounded::<ipc::Incoming>();
        bench.runner.update(&mut bench.cx, |runner, _| runner.app_requests = Some(sender));
        bench.send("call mcp__agent-hub__task_get {}");
        bench.wait("the call", |runner| runner.app_calls.len() == 1);
        bench.runner.update(&mut bench.cx, ThreadRunner::stop);
        bench.wait("the end", |runner| !runner.transcript.busy && !runner.has_session());
        assert!(bench.read(|runner| runner.app_calls.is_empty()));
        drop(requests);
        bench.send("after it");
        bench.wait("the next reply", |runner| answered(runner, "OK: after it"));
    }

    #[test]
    fn the_questions_of_the_apps_own_agent_wait_on_their_card() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        let ask = r#"call ask_user {"questions": [{"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]}]}"#;
        let waiting = |runner: &ThreadRunner| {
            let asks = |item: &Item| matches!(item, Item::Tool(tool) if matches!(tool.status, ToolStatus::Asking(_)));
            runner.transcript.items.iter().rposition(asks)
        };
        bench.send(ask);
        bench.wait("the question", |runner| waiting(runner).is_some());
        let at = bench.read(|runner| waiting(runner).unwrap());
        let answer = PromptAnswer::Answers(vec![ar_agents::Answer::picked(["Blue"])]);
        bench.runner.update(&mut bench.cx, |runner, cx| runner.answer_prompt(at, &answer, cx));
        bench.wait("what it heard", |runner| answered(runner, "Heard: The user answered:\n- Which color? Blue"));
        bench.send(ask);
        bench.wait("the question again", |runner| waiting(runner).is_some());
        let at = bench.read(|runner| waiting(runner).unwrap());
        bench.runner.update(&mut bench.cx, |runner, cx| runner.answer(at, false, cx));
        bench.wait("what it heard", |runner| answered(runner, "Refused: The user skipped the questions"));
    }

    /// What Agent Hub's own agent was given with its last prompt: the messages of its stored
    /// conversation, and the prompt.
    fn given(bench: &Bench) -> (Vec<String>, String) {
        let log = std::fs::read_to_string(bench.folder.join("hub-prompts.jsonl")).unwrap();
        let last: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        let before = last["before"].as_array().unwrap().iter().map(|text| text.as_str().unwrap().to_owned()).collect();
        (before, last["text"].as_str().unwrap().to_owned())
    }

    /// The thread as the app opens it again: from what's stored alone.
    fn reopen(bench: &mut Bench) {
        let meta = bench.meta();
        bench.runner.update(&mut bench.cx, |runner, _| runner.save_conversation()).unwrap();
        let (offset, items) =
            crate::data::database().read(|read| thread_data::transcript_tail(read, &meta.id, TRANSCRIPT_PAGE)).unwrap();
        let planner = bench.read(|runner| runner.planner);
        let init = ThreadInit { id: meta.id.clone(), meta: Some(meta), items, offset, bot: None, planner };
        let old = bench.runner.clone();
        bench.runner = bench.cx.update(|cx| {
            let (app, cwd, folder) = old.read_with(cx, |old, _| {
                let app = SharedContext {
                    agents: old.agents.clone(),
                    catalog: old.catalog.clone(),
                    app_socket: None,
                    app_requests: None,
                    store: old.store.clone(),
                    policies: old.policies.clone(),
                    reviews: old.reviews.clone(),
                };
                (app, old.cwd.clone(), old.folder.clone())
            });
            cx.new(|cx| ThreadRunner::new(app, cwd, init, folder, ToolPolicy::default(), cx))
        });
    }

    /// Whether Agent Hub's own agent was told to only read, with each prompt it was given.
    fn only_read(bench: &Bench) -> Vec<bool> {
        let log = std::fs::read_to_string(bench.folder.join("hub-prompts.jsonl")).unwrap();
        log.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["readOnly"] == true).collect()
    }

    #[test]
    fn a_planners_session_only_reads_also_for_a_message_that_waited_over_a_restart() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("one");
        bench.wait("the reply", |runner| answered(runner, "OK: one"));
        bench.runner.update(&mut bench.cx, |runner, _| runner.planner = true);
        bench.send("two");
        bench.wait("the next reply", |runner| answered(runner, "OK: two"));
        // What waited for it since the app's last run starts its session as the app opens the thread.
        let message = Queued {
            id: message_id(),
            text: "three".to_owned(),
            attachments: Vec::new(),
            images: Vec::new(),
            origin: Origin::Task,
            cards: Vec::new(),
            pauses: Vec::new(),
        };
        let (repo, thread) = bench.read(|runner| (runner.cwd.clone(), runner.id.clone()));
        let enqueue = ThreadAction::Enqueue { repo, thread, message };
        crate::data::database().apply(&ar_data::Actor::App, &enqueue).unwrap();
        reopen(&mut bench);
        bench.wait("the waiting message's reply", |runner| answered(runner, "OK: three"));
        assert_eq!(only_read(&bench), [false, true, true]);
    }

    fn rewind(bench: &mut Bench, index: usize) -> Option<Queued> {
        bench.runner.update(&mut bench.cx, |runner, cx| runner.rewind(index, cx))
    }

    #[test]
    fn the_apps_own_agent_goes_on_from_its_stored_conversation() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("one");
        bench.wait("the reply", |runner| answered(runner, "OK: one"));
        assert_eq!(given(&bench), (vec![], "one".to_owned()));
        bench.send("two");
        bench.wait("the next reply", |runner| answered(runner, "OK: two"));
        assert_eq!(given(&bench).0, ["one", "OK: one"]);
        reopen(&mut bench);
        bench.send("three");
        bench.wait("the reply after the restart", |runner| answered(runner, "OK: three"));
        assert_eq!(given(&bench).0, ["one", "OK: one", "two", "OK: two"]);

        // Edited, the message and what followed go from both.
        assert_eq!(rewind(&mut bench, 2).unwrap().text, "two");
        bench.send("other");
        bench.wait("the edited message's reply", |runner| answered(runner, "OK: other"));
        assert_eq!(given(&bench), (vec!["one".to_owned(), "OK: one".to_owned()], "other".to_owned()));
        assert_eq!(bench.lines(), ["User: one", "Agent: OK: one", "User: other", "Agent: OK: other"]);
        // The first one too: nothing's left.
        rewind(&mut bench, 0).unwrap();
        let id = bench.read(|runner| runner.id.clone());
        assert_eq!(crate::data::database().read(|read| thread_data::last_entry(read, &id)).unwrap(), None);
        bench.send("anew");
        bench.wait("the first reply", |runner| answered(runner, "OK: anew"));
        assert_eq!(given(&bench).0, [""; 0]);
    }

    #[test]
    fn a_message_the_apps_own_agent_never_took_in_goes_with_the_next() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("one");
        bench.wait("the reply", |runner| answered(runner, "OK: one"));
        bench.send("lost words");
        bench.wait("the end of its process", |runner| !runner.transcript.busy && !runner.has_session());
        bench.runner.update(&mut bench.cx, ThreadRunner::carry_on);
        bench.wait("the turn to go on", |runner| answered(runner, CARRY_ON_MESSAGE));
        let (before, prompt) = given(&bench);
        assert_eq!(before, ["one", "OK: one"]);
        assert_eq!(prompt, format!("{UNHEARD_NOTE}\n\nlost words\n\n{UNHEARD_END}\n\n{CARRY_ON_MESSAGE}"));
        // It has it now, and tried again, a message goes once.
        bench.send("lost again");
        bench.wait("the end of its process", |runner| !runner.transcript.busy && !runner.has_session());
        bench.runner.update(&mut bench.cx, ThreadRunner::retry);
        bench.wait("the end of the try", |runner| !runner.transcript.busy && !runner.has_session());
        assert_eq!(given(&bench).1, "lost again");
        assert_eq!(given(&bench).0.len(), 4);
    }

    #[test]
    fn a_reply_the_apps_own_agent_starts_over_shows_once() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("drops");
        let half = |item: &Item| matches!(item, Item::Agent { text, .. } if text == "Half a rep");
        bench.wait("half the reply", |runner| runner.transcript.items.iter().any(half));
        // Saved as it's written.
        bench.runner.update(&mut bench.cx, |runner, _| runner.save_conversation()).unwrap();
        std::fs::write(bench.folder.join("go"), "").unwrap();
        bench.wait("the reply", |runner| answered(runner, "Whole."));
        assert_eq!(bench.lines(), ["User: drops", "Agent: Whole."]);
        reopen(&mut bench);
        assert_eq!(bench.lines(), ["User: drops", "Agent: Whole."]);
        // Its own conversation still has it, which says itself that it's left out.
        bench.send("two");
        bench.wait("the next reply", |runner| answered(runner, "OK: two"));
        assert_eq!(given(&bench).0, ["drops", "Half a rep", "Whole."]);
    }

    #[test]
    fn a_stored_conversation_that_cant_be_read_starts_over_from_the_chat() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("one");
        bench.wait("the reply", |runner| answered(runner, "OK: one"));
        // One goes missing: the next names a parent that isn't there.
        bench.runner.update(&mut bench.cx, |runner, _| {
            runner.unsaved_entries.push(StoredEntry {
                item: 1,
                entry: ar_agents::ContextEntry {
                    id: "late".into(),
                    parent: Some("gone".into()),
                    format: 3,
                    prompt: false,
                    keeps: None,
                    json: "{}".into(),
                },
            });
        });
        bench.send("two");
        bench.wait("the reply", |runner| answered(runner, "two"));
        let (before, prompt) = given(&bench);
        assert_eq!(before, [""; 0]);
        assert!(
            prompt.starts_with("Agent Hub: you're continuing work that Hub started") && prompt.contains("User: one")
        );
        assert!(prompt.ends_with("\n\ntwo"), "{prompt}");
        let mark = "Continued with a fresh Hub session · its stored conversation couldn't be read";
        assert_eq!(bench.lines()[2..4], [mark, "User: two"]);
        // From there it's as any other.
        bench.send("three");
        bench.wait("the next reply", |runner| answered(runner, "OK: three"));
        assert_eq!(given(&bench).0.len(), 2);
        assert_eq!(bench.lines().iter().filter(|line| *line == mark).count(), 1);
    }

    #[test]
    fn another_model_of_the_apps_own_agent_takes_the_conversation_up_as_it_is() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("one");
        bench.wait("the reply", |runner| answered(runner, "OK: one"));
        let session = bench.session_id();
        let small = ContinueWith { model: Some("fake/small".into()), ..to(AgentKind::Hub) };
        assert_eq!(bench.continue_with(&small, None).unwrap().label(), "Continued with Small");
        // Nothing was cut short: it waits for the next message.
        assert!(!bench.read(ThreadRunner::is_busy));
        bench.send("two");
        bench.wait("the reply", |runner| answered(runner, "OK: two"));
        assert_eq!(given(&bench), (vec!["one".to_owned(), "OK: one".to_owned()], "two".to_owned()));
        assert_eq!((bench.session_id(), bench.meta().model.as_deref()), (session, Some("fake/small")));
        // A turn that failed goes on.
        bench.send("fail");
        bench.wait("the failure", |runner| !runner.transcript.busy);
        let echo = ContinueWith { model: Some("fake/echo".into()), ..to(AgentKind::Hub) };
        bench.continue_with(&echo, None).unwrap();
        bench.wait("it to go on", |runner| answered(runner, CARRY_ON_MESSAGE));
        assert_eq!(given(&bench).0, ["one", "OK: one", "two", "OK: two", "fail"]);

        // Another agent in between: it comes back to a summary, not to what it had.
        bench.continue_with(&to(AgentKind::Claude), None).unwrap();
        bench.wait("Claude's reply", |runner| answered(runner, "Carrying on after Hub"));
        bench.continue_with(&to(AgentKind::Hub), None).unwrap();
        bench.wait("Hub's reply", |runner| answered(runner, "OK: Agent Hub: you're continuing"));
        assert_eq!(given(&bench).0, [""; 0]);
    }

    #[test]
    fn a_message_sent_as_the_turn_ends_arrives_exactly_once() {
        // The turn ends without having taken it in.
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("race");
        bench.wait("the turn to run", working);
        bench.send("and this");
        bench.wait("the next turn's reply", |runner| answered(runner, "OK: and this"));
        assert_eq!(texts(&bench), ["race", "and this"]);
        assert_eq!(bench.lines(), ["User: race", "Agent: Working on it", "User: and this", "Agent: OK: and this"]);
        assert_eq!(bench.read(|runner| runner.delivery.pending().count()), 0);

        // The turn took it in just before it ended.
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("take");
        bench.wait("the turn to run", working);
        bench.send("and this");
        bench.wait("the reply to both", |runner| answered(runner, "Took: and this"));
        assert_eq!(texts(&bench), ["take"]);
        assert_eq!(bench.lines(), ["User: take", "Agent: Working on it", "User: and this", "Agent: Took: and this"]);
        assert_eq!(bench.read(|runner| runner.delivery.pending().count()), 0);
    }

    #[test]
    fn a_stopped_or_failed_turn_of_the_apps_own_agent_holds_what_waits() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("slow");
        bench.wait("the turn to run", working);
        bench.send("later");
        bench.runner.update(&mut bench.cx, ThreadRunner::stop);
        bench.wait("the stop", |runner| !runner.transcript.busy);
        assert!(bench.read(|runner| !runner.has_session() && runner.delivery.is_paused()));
        assert_eq!(texts(&bench), ["slow"]);
        bench.runner.update(&mut bench.cx, ThreadRunner::resume);
        bench.wait("the held message's reply", |runner| answered(runner, "OK: later"));
        assert_eq!(texts(&bench), ["slow", "later"]);

        bench.send("fail");
        bench.wait("the failure", |runner| !runner.transcript.busy);
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Failed);
        bench.send("again");
        bench.wait("the reply after it", |runner| answered(runner, "OK: again"));
        // One that ends without settling was cut short, and can go on.
        bench.send("die");
        bench.wait("the end of its process", |runner| !runner.transcript.busy && !runner.has_session());
        assert!(bench.read(ThreadRunner::is_interrupted));
    }

    #[test]
    fn a_ticket_run_again_goes_on_in_its_thread_on_the_model_picked() {
        let on = |model: &str, effort: Option<&str>| AgentSpec {
            kind: AgentKind::Hub,
            model: Some(model.to_owned()),
            effort: effort.map(str::to_owned),
        };
        let run_on = |bench: &mut Bench, spec: &AgentSpec| {
            let runner = bench.runner.clone();
            bench.cx.update(|cx| runner.update(cx, |runner, cx| runner.run_on(spec, cx)));
        };
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("one");
        bench.wait("the reply", |runner| answered(runner, "OK: one") && !runner.has_session());
        run_on(&mut bench, &on("fake/small", Some("high")));
        // What the last turn ran on isn't taken for what the next one does.
        assert_eq!(
            bench.read(|runner| (runner.transcript.model.clone(), runner.transcript.effort.clone())),
            (None, None)
        );
        bench.send("two");
        bench.wait("the reply", |runner| answered(runner, "OK: two"));
        assert_eq!(given(&bench).0, ["one", "OK: one"]);
        let meta = bench.meta();
        assert_eq!((meta.model.as_deref(), meta.effort.as_deref()), (Some("fake/small"), Some("high")));
        // An effort that isn't named isn't the one from before.
        run_on(&mut bench, &on("fake/echo", None));
        assert_eq!(bench.read(|runner| runner.effort_choice.clone()), None);

        // A thread of an agent from before takes it as Hub carries it on.
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("write the notes");
        bench.wait("Claude's reply", |runner| answered(runner, "OK: write the notes"));
        let sol = on("openai-codex/gpt-6.2-sol", Some("low"));
        run_on(&mut bench, &sol);
        assert_eq!(bench.read(|runner| runner.model_choice.clone()), None);
        let runner = bench.runner.clone();
        bench.cx.update(|cx| {
            runner.update(cx, |runner, _| {
                runner.agents.retain(|agent| agent.kind != AgentKind::Claude);
                runner.agents.insert(0, DetectedAgent::missing(AgentKind::Claude));
                runner.active = 0;
            });
        });
        let to = bench.cx.read(|cx| bench.runner.read(cx).goes_on_with(cx)).unwrap().unwrap();
        assert_eq!((to.agent, to.model, to.effort), (sol.kind, sol.model, sol.effort));
    }

    #[test]
    fn a_thread_goes_on_with_the_apps_own_agent_and_back() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("write the notes");
        bench.wait("Claude's reply", |runner| answered(runner, "OK: write the notes"));
        bench.continue_with(&to(AgentKind::Hub), None).unwrap();
        bench.wait("Hub's reply", |runner| answered(runner, "OK: Agent Hub: you're continuing"));
        assert_eq!(bench.meta().agent, AgentKind::Hub);
        bench.continue_with(&to(AgentKind::Claude), None).unwrap();
        bench.wait("Claude's next reply", |runner| answered(runner, "Carrying on after Hub"));
        // Claude Code's session stays up between turns, as before.
        assert!(bench.read(ThreadRunner::has_session));
    }

    #[test]
    fn a_thread_paused_at_a_limit_goes_on_with_another_agent() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        bench.send("write the notes");
        bench.wait("Codex's reply", |runner| answered(runner, "OK: write the notes"));
        let codex_session = bench.session_id();
        assert!(codex_session.is_some());
        bench.send("hit the limit");
        bench.wait("the pause", |runner| runner.pause().is_some() && !runner.transcript.busy);
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Paused);

        let mark = bench.continue_with(&to(AgentKind::Claude), Some("Task t1: Keep the notes")).unwrap();
        assert_eq!(mark.label(), "Continued with Claude Code · ChatGPT reached its usage limit");
        // The pause is over for good: nothing of Codex's goes on by itself later.
        assert!(bench.read(|runner| runner.pause().is_none() && runner.resume_timer.is_none()));
        assert_eq!(bench.read(ThreadRunner::agent_kind), Some(AgentKind::Claude));
        bench.wait("Claude's reply", |runner| answered(runner, "Carrying on after Codex"));

        // The same thread: the conversation stays, then the mark, and Claude going on
        // without redoing what's done. What it was told isn't part of the conversation.
        let lines = bench.lines();
        assert_eq!(lines[..3], ["User: write the notes", "Agent: OK: write the notes", "User: hit the limit"]);
        let marked = lines.iter().position(|line| *line == mark.label()).expect("the mark");
        let handoff = bench.handoff();
        assert!(handoff.starts_with("Agent Hub: you're continuing work that Codex started"), "{handoff}");
        for part in [
            "ChatGPT reached its usage limit",
            "Task t1: Keep the notes",
            "User: write the notes",
            "Codex: OK: write the notes",
            "User: hit the limit",
            &bench.folder.display().to_string(),
        ] {
            assert!(handoff.contains(part), "the handoff lacks {part:?}: {handoff}");
        }
        assert_eq!(lines[marked + 1], "Agent: Carrying on after Codex. Already done, not redone: OK: write the notes");
        assert_eq!(lines.len(), marked + 2);
        assert!(!lines.iter().any(|line| line.contains(LIMIT_RESET_NOTE)));

        // A session of Claude's own, and the thread's record says so.
        let session = bench.session_id();
        assert!(session.is_some() && session != codex_session, "{session:?}");
        let meta = bench.meta();
        assert_eq!((meta.agent, meta.paused, meta.session_folder), (AgentKind::Claude, None, None));
        assert_eq!(meta.session_id, session);

        // It carries on as any thread does.
        bench.send("and the index");
        bench.wait("the next reply", |runner| answered(runner, "OK: and the index"));
        assert_eq!(bench.session_id(), session);
    }

    #[test]
    fn the_agent_that_goes_on_works_where_the_thread_does() {
        // The thread works in a folder of its own, such as the worktree its first agent made.
        let mut bench = Bench::new(AgentKind::Codex, ".codex/worktrees/notes");
        bench.send("hello");
        bench.wait("Codex's reply", |runner| answered(runner, "OK: hello"));
        let mark = bench.continue_with(&to(AgentKind::Claude), None).unwrap();
        // Nothing stopped the thread: the mark only says who goes on.
        assert_eq!(mark.label(), "Continued with Claude Code · ran on Codex before");
        bench.wait("Claude's reply", |runner| answered(runner, "Carrying on after Codex"));
        bench.send("whereami");
        let folder = bench.folder.display().to_string();
        bench.wait("where Claude runs", |runner| answered(runner, &format!("I am in {folder}.")));
        // Kept with the thread, so a later session resumes there too.
        assert_eq!(bench.meta().session_folder, Some(bench.folder.clone()));
    }

    #[test]
    fn a_chat_with_no_repo_has_its_sessions_in_a_folder_of_its_own() {
        let cx = TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(ar_data::Hub::in_memory().unwrap());
        let (no_repo, id) = (ar_store::settings::no_repo_dir(), ar_store::threads::new_thread_id(now_millis()));
        let own = ar_store::settings::no_repo_folder(&id);
        let runner = cx.update(|cx| {
            let app = SharedContext {
                agents: Vec::new(),
                catalog: cx.new(|_| Catalog::default()),
                app_socket: None,
                app_requests: None,
                store: ThreadStore::new(dir.path().join("threads")),
                policies: PolicyStore::new(hub),
                reviews: cx.new(PullRequests::new),
            };
            let folder = cx.new(|cx| Folder::new(&own, cx));
            cx.new(|cx| ThreadRunner::new(app, no_repo.clone(), ThreadInit::new(id), folder, ToolPolicy::default(), cx))
        });
        // Kept under no repo's chats, it works and starts its sessions in its own folder.
        let (cwd, session_folder) =
            runner.read_with(&cx, |runner, _| (runner.cwd().to_path_buf(), runner.session_folder.clone()));
        assert_eq!((cwd, session_folder), (no_repo, Some(own)));
    }

    #[test]
    fn a_ticket_goes_on_with_the_agents_setup_for_its_work_unless_a_model_is_named() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("draft it");
        bench.wait("Claude's reply", |runner| answered(runner, "OK: draft it"));
        let go_on = |bench: &mut Bench, to: &ContinueWith| {
            let setup = Some("sonnet".to_owned());
            bench.runner.update(&mut bench.cx, |runner, cx| runner.continue_with(to, None, setup, cx)).unwrap();
            bench.wait("the handoff's reply", |runner| !runner.transcript.busy);
            bench.read(|runner| runner.model_choice.clone())
        };
        assert_eq!(go_on(&mut bench, &to(AgentKind::Claude)).as_deref(), Some("sonnet"));
        let named = ContinueWith { model: Some("sonnet".into()), ..to(AgentKind::Claude) };
        assert_eq!(go_on(&mut bench, &named).as_deref(), Some("sonnet"));
    }

    #[test]
    fn a_thread_goes_on_the_other_way_and_with_another_model() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("draft it");
        bench.wait("Claude's reply", |runner| answered(runner, "OK: draft it"));
        let claude_session = bench.session_id();
        let codex = ContinueWith { reason: Some(" Codex knows the build ".into()), ..to(AgentKind::Codex) };
        let mark = bench.continue_with(&codex, None).unwrap();
        assert_eq!(mark.label(), "Continued with Codex · Codex knows the build");
        let reply = "Carrying on after Claude Code. Already done, not redone: OK: draft it";
        bench.wait("Codex's reply", |runner| answered(runner, reply));
        let codex_session = bench.session_id();
        assert!(codex_session.is_some() && codex_session != claude_session);
        assert_eq!(bench.meta().agent, AgentKind::Codex);

        // The same agent with another of its models: a session of its own too.
        let astra =
            ContinueWith { model: Some("GPT-6.2-Astra".into()), effort: Some("high".into()), ..to(AgentKind::Codex) };
        let mark = bench.continue_with(&astra, None).unwrap();
        assert_eq!((mark.with.as_str(), mark.from.as_str()), ("Codex GPT-6.2-Astra", "Codex GPT-6.2-Sol"));
        bench.wait("the other model's reply", |runner| answered(runner, "Carrying on after Codex GPT-6.2-Sol."));
        assert!(bench.session_id().is_some() && bench.session_id() != codex_session);
        assert_eq!(bench.read(|runner| runner.transcript.model.clone()).as_deref(), Some("gpt-6.2-astra"));
        let meta = bench.meta();
        assert_eq!((meta.model.as_deref(), meta.effort.as_deref()), (Some("gpt-6.2-astra"), Some("high")));
        // What Claude said is still Claude's in what the next agent is told.
        let handoff = bench.handoff();
        assert!(handoff.contains("Claude Code: OK: draft it"), "{handoff}");
    }

    #[test]
    fn a_thread_whose_agent_goes_on_by_itself_is_running_and_saved_so() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        // Every save, as the state it saved.
        let saved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _saves = bench.cx.update(|cx| {
            let saved = saved.clone();
            cx.subscribe(&bench.runner, move |runner, _: &SaveThread, cx| {
                saved.borrow_mut().push(runner.read(cx).state());
            })
        });
        bench.send("run the background job");
        // The job ends and the agent takes up its work with no message.
        bench.wait("the agent to go on by itself and finish", |runner| answered(runner, "step 30."));
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        // Its first turn ended idle with the job running; the turn it took by itself was
        // saved as running as soon as it started, and idle again once it ended.
        let saved = saved.borrow();
        let first_ended = saved.iter().position(|state| *state == ThreadState::Idle).expect("an idle save");
        let after = &saved[first_ended..];
        let went_on = after.iter().position(|state| *state == ThreadState::Running);
        assert!(went_on.is_some(), "saved as running when it went on: {saved:?}");
        assert!(after[..went_on.unwrap_or(0)].iter().all(|state| *state == ThreadState::Idle), "{saved:?}");
        assert_eq!(saved.last(), Some(&ThreadState::Idle));
    }

    #[test]
    fn a_thread_moves_in_its_list_as_the_user_writes_and_a_turn_ends_but_not_as_its_agent_works() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.runner.update(&mut bench.cx, |runner, _| runner.moved = 1);
        bench.send("slow going");
        assert!(bench.meta().moved > 1, "written in");
        bench.runner.update(&mut bench.cx, |runner, _| runner.moved = 1);
        bench.wait("the agent to be some way in", |runner| {
            runner
                .transcript
                .items
                .iter()
                .any(|item| matches!(item, Item::Agent { text, .. } if text.contains("step 2.")))
        });
        let meta = bench.meta();
        assert_eq!(meta.moved, 1);
        assert!(meta.updated > 1, "what says when it was last active goes on");
        bench.runner.update(&mut bench.cx, ThreadRunner::stop);
        bench.wait("the turn to end", |runner| !runner.transcript.busy);
        assert!(bench.meta().moved > 1, "its turn ended");
    }

    #[test]
    fn a_turn_that_ends_with_background_work_counts_as_running_until_it_ends() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        let done = bench.folder.join("job-done");
        bench.send(&format!("run the background job until {}", done.display()));
        bench.wait("the turn to end with the job running", |runner| answered(runner, "Started the job."));
        assert!(bench.read(ThreadRunner::in_background));
        // Only for display: the thread is still between turns.
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        assert!(!bench.read(ThreadRunner::is_busy));
        // Its record says so, for a restart to resume it.
        assert!(bench.meta().background);
        std::fs::write(done, "").unwrap();
        bench.wait("the agent to go on by itself and finish", |runner| answered(runner, "step 30."));
        assert!(!bench.read(ThreadRunner::in_background));
        assert!(!bench.meta().background);
    }

    #[test]
    fn a_thread_paused_with_background_work_isnt_one_to_resume_after_a_restart() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send(&format!("run the background job until {}", bench.folder.join("never").display()));
        bench.wait("the turn to end with the job running", |runner| answered(runner, "Started the job."));
        let by = PausedBy { name: "Keeper".into(), reason: None, operator: false };
        bench.runner.update(&mut bench.cx, |runner, cx| runner.pause_for(by, None, cx));
        assert!(!bench.meta().background);
    }

    #[test]
    fn a_waiting_question_wins_over_background_work() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        let done = bench.folder.join("job-done");
        bench.send(&format!("run the background job until {}", done.display()));
        bench.wait("the turn to end with the job running", ThreadRunner::in_background);
        // What runs in the background asks for a permission.
        let request = ar_agents::PermissionRequest {
            id: "ask".into(),
            tool_call_id: None,
            tool: "Bash".into(),
            kind: ar_agents::ToolKind::Run,
            summary: "make check".into(),
            input: "make check".into(),
            always: None,
            prompt: None,
        };
        bench.runner.update(&mut bench.cx, |runner, cx| runner.on_event(Event::PermissionRequest(request), cx));
        assert!(!bench.read(ThreadRunner::in_background));
    }

    #[test]
    fn a_usage_pause_ends_when_the_agent_starts_a_turn() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        let saved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _saves = bench.cx.update(|cx| {
            let saved = saved.clone();
            cx.subscribe(&bench.runner, move |runner, _: &SaveThread, cx| {
                let runner = runner.read(cx);
                saved.borrow_mut().push((runner.state(), runner.meta(cx).and_then(|meta| meta.paused).is_some()));
            })
        });
        bench.send("run the background job");
        // A usage limit pauses it with its job running, until a reset hours away.
        bench.runner.update(&mut bench.cx, ThreadRunner::test_pause);
        // The limit lifts early (a reset the user applied) and the agent goes on by
        // itself as its job ends: no longer paused, running, then idle.
        bench.wait("the agent to go on by itself and finish", |runner| answered(runner, "step 30."));
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        assert!(bench.read(|runner| runner.pause().is_none()));
        assert!(bench.meta().paused.is_none());
        let saved = saved.borrow();
        let paused = saved.iter().position(|(state, _)| *state == ThreadState::Paused).expect("saved paused");
        let after = &saved[paused..];
        let went_on = after.iter().position(|(state, _)| *state == ThreadState::Running).expect("then running");
        assert!(!after[went_on].1, "saved without its pause as it went on: {saved:?}");
        assert_eq!(saved.last(), Some(&(ThreadState::Idle, false)));
    }

    #[test]
    fn a_thread_whose_program_is_missing_stays_its_agents() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        bench.send("write the notes");
        bench.wait("Codex's reply", |runner| answered(runner, "OK: write the notes"));
        let session = bench.session_id();
        // With nobody to take over.
        let mut agents = bench.without(AgentKind::Codex);
        agents.retain(|agent| agent.kind != AgentKind::Hub);
        bench.reload(None, agents);
        let meta = bench.meta();
        assert_eq!((meta.agent, meta.session_id), (AgentKind::Codex, session));
        // Nothing starts it, and the thread says why.
        let sent = bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.send_user("and the changelog".into(), Vec::new(), Vec::new(), cx)
        });
        assert!(!sent);
        assert_eq!(bench.lines().last().unwrap(), "Error: Codex isn't installed.");
        assert_eq!(bench.meta().agent, AgentKind::Codex);
    }

    /// Waits until Agent Hub's own agent has had `count` prompts and answered the last.
    #[track_caller]
    fn hub_had(bench: &mut Bench, count: usize) -> Vec<String> {
        let folder = bench.folder.clone();
        bench.wait("Hub's turns", |runner| {
            let log = std::fs::read_to_string(folder.join("hub-prompts.jsonl")).unwrap_or_default();
            log.lines().count() >= count && !runner.transcript.busy
        });
        texts(bench)
    }

    /// A thread on Codex that has had a turn.
    fn codex_thread() -> Bench {
        let mut bench = Bench::new(AgentKind::Codex, "");
        bench.send("write the notes");
        bench.wait("Codex's reply", |runner| answered(runner, "OK: write the notes"));
        bench
    }

    #[test]
    fn a_message_the_app_delivers_waits_to_be_asked_for_unless_in_full_access() {
        let mut bench = codex_thread();
        bench.reload_without(AgentKind::Codex, PermissionMode::Auto, None);
        bench.deliver("add the changelog");
        assert_eq!(bench.meta().agent, AgentKind::Codex);
        assert!(bench.read(ThreadRunner::is_held));
        assert_eq!(texts(&bench), Vec::<String>::new());
        // Asked for, it goes on with Hub: the handoff, then what waited.
        bench.runner.update(&mut bench.cx, ThreadRunner::resume);
        let prompts = hub_had(&mut bench, 2);
        assert!(prompts[0].contains("in place of Codex."), "{}", prompts[0]);
        assert!(prompts[0].contains("Whatever Codex had running in the background"), "{}", prompts[0]);
        assert_eq!(prompts[1..], ["add the changelog"]);
        assert_eq!(bench.meta().agent, AgentKind::Hub);

        // In Full access it goes by itself, reopening a done thread.
        let mut bench = codex_thread();
        bench.runner.update(&mut bench.cx, ThreadRunner::mark_done);
        bench.reload_without(AgentKind::Codex, PermissionMode::FullAccess, None);
        bench.deliver("add the changelog");
        let prompts = hub_had(&mut bench, 2);
        assert_eq!(prompts[1..], ["add the changelog"]);
        assert_eq!((bench.meta().agent, bench.meta().state), (AgentKind::Hub, ThreadState::Idle));
    }

    #[test]
    fn a_turn_the_restart_cut_off_goes_on_with_the_apps_own_agent_once() {
        for mode in [PermissionMode::Auto, PermissionMode::FullAccess] {
            let mut bench = Bench::new(AgentKind::Claude, "");
            bench.send("go slow");
            bench.wait("the turn", |runner| runner.transcript.busy && runner.transcript.session_id.is_some());
            let meta = bench.cut_off();
            bench.reload_without(AgentKind::Claude, mode, Some(meta));
            // What `resume_batch` does.
            let went = bench.runner.update(&mut bench.cx, ThreadRunner::resume_after_restart);
            bench.cx.run_until_parked();
            assert_eq!(went, mode == PermissionMode::FullAccess);
            if !went {
                assert_eq!((bench.meta().agent, texts(&bench).len()), (AgentKind::Claude, 0));
                // Continue in the chat asks for it.
                bench.runner.update(&mut bench.cx, ThreadRunner::carry_on);
            }
            // The handoff alone: it stands for the message about the restart.
            let prompts = hub_had(&mut bench, 1);
            assert_eq!(prompts.len(), 1, "{prompts:#?}");
            assert!(prompts[0].starts_with(ar_agents::handoff::CONTINUATION), "{}", prompts[0]);
        }
    }

    #[test]
    fn a_usage_pause_of_an_agent_thats_gone_waits_for_its_plans_reset() {
        for mode in [PermissionMode::Auto, PermissionMode::FullAccess] {
            let mut bench = codex_thread();
            bench.send("hit the limit");
            bench.wait("the pause", |runner| runner.pause().is_some() && !runner.transcript.busy);
            let waiting = |bench: &mut Bench| bench.deliver("add the changelog");
            waiting(&mut bench);
            bench.reload_without(AgentKind::Codex, mode, None);
            bench.runner.update(&mut bench.cx, ThreadRunner::check_pause);
            bench.cx.run_until_parked();
            // Hub goes on with it on the same plan, which takes nothing yet.
            assert!(bench.read(|runner| runner.pause().is_some()), "{mode:?}");
            assert_eq!(texts(&bench).len(), 0);
            bench.runner.update(&mut bench.cx, |runner, cx| {
                runner.pause.as_mut().unwrap().until = Some(now() - LIMIT_GRACE - 1);
                runner.resume_after = 0;
                runner.check_pause(cx);
            });
            bench.cx.run_until_parked();
            if mode == PermissionMode::Auto {
                assert!(bench.read(|runner| runner.pause().is_some()));
                assert_eq!(texts(&bench).len(), 0);
                bench.runner.update(&mut bench.cx, ThreadRunner::resume);
            }
            let prompts = hub_had(&mut bench, 1);
            assert!(prompts[0].starts_with(ar_agents::handoff::CONTINUATION), "{}", prompts[0]);
            assert!(bench.read(|runner| runner.pause().is_none()));
        }
    }

    #[test]
    fn a_thread_whose_agent_is_gone_keeps_its_provider_and_says_what_it_ran_on() {
        let model = |id: &str| ModelOption {
            id: id.into(),
            model: None,
            name: id.into(),
            efforts: vec!["low".into(), "high".into()],
            detail: None,
        };
        let (sol, opus) = ("openai-codex/gpt-6.2-sol", "claude-code/claude-opus-5-6");
        for (from, ran_on, expected) in [
            (AgentKind::Claude, "opus", opus),
            (AgentKind::Codex, "gpt-6.2-sol", sol),
            (AgentKind::Codex, "gpt-5", sol),
        ] {
            let mut bench = Bench::new(from, "");
            bench
                .runner
                .update(&mut bench.cx, |runner, _| runner.choose(from, Some(ran_on.into()), Some("high".into())));
            bench.send("write the notes");
            bench.wait("the reply", |runner| answered(runner, "write the notes"));
            let session = bench.session_id();
            bench.catalog.update(&mut bench.cx, |catalog, _| {
                catalog.models.insert(AgentKind::Hub, vec![model(sol), model(opus)]);
            });
            bench.reload_without(from, PermissionMode::FullAccess, None);
            bench.deliver("add the changelog");
            let prompts = hub_had(&mut bench, 2);
            assert_eq!(prompts[1..], ["add the changelog"]);
            let meta = bench.meta();
            assert_eq!((meta.agent, meta.model.as_deref()), (AgentKind::Hub, Some(expected)), "{ran_on}");
            assert_eq!(meta.effort.as_deref(), Some("high"));
            // Its old session is on the mark, for the way back.
            let previous = bench.read(|runner| {
                runner.transcript.items.iter().find_map(|item| match item {
                    Item::FreshSession { continued: Some(continued), .. } => continued.previous.clone(),
                    _ => None,
                })
            });
            let previous = previous.unwrap();
            assert_eq!((previous.agent, previous.session_id), (from, session));
            assert_eq!(previous.model.as_deref(), Some(ran_on));
        }
    }

    #[test]
    fn a_thread_whose_provider_is_signed_out_waits_with_its_message() {
        let mut bench = codex_thread();
        let opus = ModelOption {
            id: "claude-code/claude-opus-5-6".into(),
            model: None,
            name: "Claude Opus 5.6".into(),
            efforts: Vec::new(),
            detail: None,
        };
        bench.catalog.update(&mut bench.cx, |catalog, _| {
            catalog.models.insert(AgentKind::Hub, vec![opus]);
        });
        let agents = bench.without(AgentKind::Codex);
        bench.reload(None, agents);
        let why = bench.runner.update(&mut bench.cx, |runner, cx| runner.take_over(cx)).unwrap().unwrap_err();
        assert!(why.starts_with("ChatGPT isn't signed in"), "{why}");
        // It's still Codex's, until someone signs in or picks another model.
        assert_eq!(bench.meta().agent, AgentKind::Codex);
    }

    #[test]
    fn someones_pause_holds_until_resumed_also_when_the_agent_is_gone() {
        let mut bench = codex_thread();
        bench.runner.update(&mut bench.cx, |runner, cx| runner.pause_for(hubie("pausing all work"), None, cx));
        bench.reload_without(AgentKind::Codex, PermissionMode::FullAccess, None);
        bench.deliver("add the changelog");
        assert_eq!((bench.meta().agent, texts(&bench).len()), (AgentKind::Codex, 0));
        assert!(bench.runner.update(&mut bench.cx, ThreadRunner::resume_pause));
        let prompts = hub_had(&mut bench, 2);
        assert_eq!(prompts[1..], ["add the changelog"]);
    }

    #[test]
    fn an_answer_to_a_question_held_over_a_restart_reaches_the_apps_own_agent_once() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("question");
        bench.wait("the question", |runner| runner.transcript.requests().next().is_some());
        let meta = bench.cut_off();
        bench.reload_without(AgentKind::Claude, PermissionMode::Auto, Some(meta));
        let index = bench.read(|runner| runner.transcript.held_questions().next().unwrap().0);
        let answer = PromptAnswer::Answers(vec![ar_agents::Answer::picked(["Plum"])]);
        bench.runner.update(&mut bench.cx, |runner, cx| runner.answer_prompt(index, &answer, cx));
        let prompts = hub_had(&mut bench, 1);
        assert_eq!(prompts.len(), 1, "{prompts:#?}");
        assert_eq!(prompts[0].matches(HELD_NOTE).count(), 1, "{}", prompts[0]);
        assert!(prompts[0].contains("Plum"), "{}", prompts[0]);
    }

    fn colour() -> Vec<ar_agents::Question> {
        let option = |label: &str| ar_agents::Choice { label: label.into(), description: String::new() };
        vec![ar_agents::Question {
            question: "Which colour?".into(),
            header: String::new(),
            options: vec![option("Red"), option("Blue")],
            multiple: false,
        }]
    }

    /// Codex asks in a turn on `text`, as its `ask_user` does; the request's id.
    fn codex_asks(bench: &mut Bench, text: &str) -> String {
        bench.runner.update(&mut bench.cx, |runner, cx| {
            if runner.works_for().is_some() {
                runner.deliver(text.to_owned(), Origin::Task, cx);
            } else {
                assert!(runner.send_user(text.to_owned(), Vec::new(), Vec::new(), cx));
            }
            runner.ask_user(colour(), cx).unwrap();
            runner.transcript.posted().last().unwrap().1.id.clone()
        })
    }

    fn pick(bench: &mut Bench, label: &str) {
        let at = bench.read(|runner| runner.transcript.posted().next().unwrap().0);
        let answer = PromptAnswer::Answers(vec![ar_agents::Answer::picked([label])]);
        bench.runner.update(&mut bench.cx, |runner, cx| runner.answer_prompt(at, &answer, cx));
    }

    fn ended(bench: &mut Bench) {
        bench.wait("the turn's end", |runner| !runner.transcript.busy);
    }

    /// How many messages with `text` the agent was sent.
    fn sent(bench: &Bench, text: &str) -> usize {
        bench.lines().iter().filter(|line| line.starts_with("App: ") && line.contains(text)).count()
    }

    #[test]
    fn a_question_of_codex_outlives_its_turn_and_a_restart_and_the_answer_is_a_message() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        let ends = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        bench.cx.update(|cx| {
            let ends = ends.clone();
            cx.subscribe(&bench.runner, move |_, event: &ThreadEvent, _| {
                if let ThreadEvent::TurnEnded { background, .. } = event {
                    ends.borrow_mut().push(*background);
                }
            })
            .detach();
        });
        let id = codex_asks(&mut bench, "pick a colour");
        ended(&mut bench);
        assert_eq!(*ends.borrow(), [true], "it goes on once it's answered");
        assert!(bench.read(|runner| runner.asks_operator() && runner.transcript.ended_asking()));
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        let open = |bench: &Bench| bench.meta().open_questions;
        assert_eq!(open(&bench), Some(OpenQuestions { at: 1, told: Vec::new() }));
        bench.runner.update(&mut bench.cx, |runner, cx| runner.route(id.clone(), cx));

        // It waits through a restart, told already, and its session goes on with the answer.
        let session = bench.session_id();
        bench.reload_without(AgentKind::Claude, PermissionMode::Auto, None);
        assert!(bench.read(|runner| runner.asks_operator() && runner.is_routed(&id) && !runner.is_busy()));
        assert_eq!(open(&bench), Some(OpenQuestions { at: 1, told: vec![id.clone()] }));
        pick(&mut bench, "Blue");
        bench.wait("the reply", |runner| answered(runner, "Picked: Blue"));
        assert_eq!((sent(&bench, "Which colour?"), open(&bench), bench.session_id()), (1, None, session));
        assert!(bench.read(|runner| !runner.asks_operator() && !runner.is_routed(&id)));

        // Skipped, it hears that too; a second answer goes nowhere.
        codex_asks(&mut bench, "pick again");
        ended(&mut bench);
        let at = bench.read(|runner| runner.transcript.posted().next().unwrap().0);
        for _ in 0..2 {
            bench.runner.update(&mut bench.cx, |runner, cx| runner.answer(at, false, cx));
        }
        bench.wait("the reply", |runner| answered(runner, "were skipped, without an answer"));
        assert_eq!(sent(&bench, "were skipped"), 1);
    }

    #[test]
    fn a_question_of_codex_closes_with_a_stop_a_message_in_its_place_and_its_thread() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        let asked = |runner: &ThreadRunner| {
            let tools = runner.transcript.items.iter().filter_map(|item| match item {
                Item::Tool(tool) if tool.asked.is_some() => Some(tool.status.clone()),
                _ => None,
            });
            tools.collect::<Vec<_>>()
        };
        let closed = |bench: &Bench, count: usize| {
            assert_eq!(bench.read(asked), vec![ToolStatus::Interrupted; count]);
            assert!(!bench.read(ThreadRunner::asks_operator) && bench.meta().open_questions.is_none());
        };
        codex_asks(&mut bench, "go slow");
        bench.wait("its words", working);
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.stop(cx);
            // What it still asks as it's stopped isn't.
            assert!(runner.ask_user(colour(), cx).is_err());
        });
        ended(&mut bench);
        closed(&bench, 1);
        assert_eq!(bench.lines().last().unwrap(), "Other", "stopped, and nothing went on");

        codex_asks(&mut bench, "ask me");
        ended(&mut bench);
        // What the app says leaves it open; the user's own words take the answer's place.
        bench.deliver("news of the ticket");
        ended(&mut bench);
        assert!(bench.read(ThreadRunner::asks_operator));
        bench.send("neither, use green");
        closed(&bench, 2);
        bench.wait("the reply", |runner| answered(runner, "OK: neither, use green"));

        codex_asks(&mut bench, "ask me");
        ended(&mut bench);
        bench.runner.update(&mut bench.cx, ThreadRunner::mark_done);
        closed(&bench, 3);

        codex_asks(&mut bench, "go slow");
        bench.runner.update(&mut bench.cx, ThreadRunner::stop_for_delete);
        closed(&bench, 4);
    }

    #[test]
    fn what_a_bots_codex_asks_is_the_bots_to_answer_also_after_a_restart() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.set_task_party(Some(Participant::Bot("hubie".into())), cx);
        });
        let id = codex_asks(&mut bench, "pick a colour");
        ended(&mut bench);
        assert!(bench.read(|runner| runner.asks_bot() && !runner.asks_operator() && runner.unrouted().len() == 1));
        bench.runner.update(&mut bench.cx, |runner, cx| runner.route(id.clone(), cx));
        bench.reload_without(AgentKind::Claude, PermissionMode::Auto, None);
        // The bot was told before: it isn't asked twice.
        assert!(bench.read(|runner| runner.asks_bot() && !runner.asks_operator() && runner.unrouted().is_empty()));
        // The operator only reads it.
        pick(&mut bench, "Red");
        assert!(bench.read(ThreadRunner::asks_bot));
        let decide = |bench: &mut Bench| {
            let blue = Decision::Answers(vec![ar_agents::Answer::picked(["blue"])]);
            bench.runner.update(&mut bench.cx, |runner, cx| runner.decide(&id, &blue, cx))
        };
        decide(&mut bench).unwrap();
        bench.wait("the reply", |runner| answered(runner, "Picked: Blue"));
        assert!(decide(&mut bench).unwrap_err().contains("doesn't wait any more"));
        assert_eq!(sent(&bench, "Which colour?"), 1);
    }

    #[test]
    fn an_open_question_goes_on_with_the_agent_that_takes_the_thread() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        codex_asks(&mut bench, "pick a colour");
        ended(&mut bench);
        bench.continue_with(&to(AgentKind::Hub), None).unwrap();
        ended(&mut bench);
        assert!(bench.handoff().contains("still open: the answer comes as a message"), "{}", bench.handoff());
        pick(&mut bench, "Blue");
        bench.wait("the answer on its way", |runner| runner.transcript.posted().next().is_none());
        assert_eq!(sent(&bench, "Picked: Blue"), 1);
    }

    /// Makes the bench's repo a git one, with a commit, and returns how to run git in it.
    fn git_repo(bench: &Bench) -> impl Fn(&[&str]) + use<> {
        let repo = bench.repo.clone();
        let git = move |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            command.current_dir(&repo).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args);
            assert!(command.output().unwrap().status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        git
    }

    #[test]
    fn a_worktree_the_app_removed_is_made_again_before_the_handoff() {
        let mut bench = codex_thread();
        let git = git_repo(&bench);
        let folder = bench.repo.join(".codex/worktrees/notes");
        git(&["worktree", "add", "-q", "-b", "notes", folder.to_str().unwrap()]);
        // As the app removes a done thread's worktree.
        let hub = crate::data::database();
        let thread = bench.read(|runner| runner.id.clone());
        let branch = Some("notes".to_owned());
        let remove =
            GitAction::RemoveWorktree { thread: thread.clone(), folder: folder.clone(), branch, how: How::Asked };
        hub.apply(&ar_data::Actor::Operator, &remove).unwrap();
        git(&["worktree", "remove", folder.to_str().unwrap()]);
        let connector = ar_data::Actor::Connector { name: git_data::CONNECTOR.into() };
        hub.apply(&connector, &GitAction::Removed { thread, folder: folder.clone(), result: Ok(None) }).unwrap();
        bench.reload_without(AgentKind::Codex, PermissionMode::Auto, None);
        bench.send("add the changelog");
        bench.wait("Hub's turn", |runner| !runner.transcript.busy && runner.session_folder.is_some());
        assert_eq!(bench.read(|runner| runner.session_folder.clone()), Some(folder.clone()));
        let handoff = bench.handoff();
        assert!(folder.is_dir() && handoff.contains("You work in the same folder"), "{handoff}");
        assert!(handoff.contains("on the branch notes"), "{handoff}");
    }

    #[test]
    fn a_thread_whose_worktree_is_gone_gets_a_new_one_never_the_repos_folder() {
        let mut bench = codex_thread();
        let _git = git_repo(&bench);
        let gone = bench.repo.join(".codex/worktrees/notes");
        let meta = ThreadMeta { workspace: Some(gone.clone()), ..bench.meta() };
        bench.reload_without(AgentKind::Codex, PermissionMode::Auto, Some(meta));
        bench.send("add the changelog");
        // The new worktree is where the thread's session works from now on.
        bench.wait("Hub's turn", |runner| !runner.transcript.busy && runner.session_folder.is_some());
        let folder = bench.read(|runner| runner.session_folder.clone().unwrap());
        assert_ne!(folder, bench.repo);
        assert!(folder.starts_with(bench.repo.join(".agent-hub/worktrees").canonicalize().unwrap()), "{folder:?}");
        let handoff = bench.handoff();
        assert!(handoff.contains(&format!("{}, is gone", gone.display())), "{handoff}");
        assert!(!handoff.contains("You work in the same folder"), "{handoff}");
    }

    /// Reads every Claude Code and Codex thread of a real database in full,
    /// parses its edits and builds the handoff that would carry it on:
    /// `AGENT_HUB_DB_COPY=<copy> cargo test -p agent-hub old_threads_of_a_real -- --ignored --nocapture`.
    /// On a copy, never the live one.
    #[test]
    #[ignore = "needs a copy of a real database"]
    fn old_threads_of_a_real_database_read_and_hand_over() {
        let path = PathBuf::from(std::env::var_os("AGENT_HUB_DB_COPY").expect("AGENT_HUB_DB_COPY names a copy"));
        let threads = ar_data::Hub::read_file(&path, thread_data::all).unwrap();
        let bots = ar_data::Hub::read_file(&path, ar_store::bots::all).unwrap();
        let mut counts = std::collections::BTreeMap::<&str, [usize; 4]>::new();
        for thread in threads.iter().filter(|thread| thread.meta.agent != AgentKind::Hub) {
            let meta = &thread.meta;
            let items =
                ar_data::Hub::read_file(&path, |read| thread_data::transcript(read, &meta.id, 0..1_000_000_000))
                    .unwrap_or_else(|err| panic!("{} doesn't read: {err}", meta.id));
            let [read, total, edits, longest] = counts.entry(meta.agent.name()).or_default();
            *read += 1;
            *total += items.len();
            *edits += items
                .iter()
                .filter(|item| matches!(item, Item::Tool(tool) if !agents::edits(&tool.name, &tool.input).is_empty()))
                .count();
            let continuation = Continuation {
                previous: meta.agent.name(),
                items: &items,
                plan: &meta.plan,
                background_ended: true,
                bot: bots.iter().any(|bot| bot.thread == meta.id),
                ..Continuation::default()
            };
            let handoff = continuation_prompt(&continuation, HANDOFF_CAP);
            assert!(handoff.chars().count() <= HANDOFF_CAP, "{}: {}", meta.id, handoff.len());
            // The bots' to read through by hand, beside the copy.
            if let Some(bot) = bots.iter().find(|bot| bot.thread == meta.id) {
                std::fs::write(path.with_extension(format!("{}.txt", bot.id)), &handoff).unwrap();
            }
            *longest = (*longest).max(handoff.chars().count());
        }
        for (agent, [threads, items, edits, longest]) in counts {
            eprintln!("{agent}: {threads} threads, {items} items, {edits} edits, longest handoff {longest}");
        }
    }

    /// The user's last message but one is taken back and `text` sent in its place.
    fn edit(bench: &mut Bench, text: &str) {
        let at = bench.read(|runner| {
            let users = |item: &Item| matches!(item, Item::User { .. });
            let mut found = runner.transcript.items.iter().enumerate().filter(|(_, item)| users(item)).rev();
            found.nth(1).unwrap().0
        });
        let taken = bench.runner.update(&mut bench.cx, |runner, cx| runner.rewind(at, cx));
        assert!(taken.is_some());
        bench.send(text);
    }

    #[test]
    fn an_edited_message_drops_what_followed_from_the_agents_conversation_too() {
        for agent in [AgentKind::Claude, AgentKind::Codex] {
            let mut bench = Bench::new(agent, "");
            for text in ["one", "two", "three"] {
                bench.send(text);
                bench.wait("the reply", |runner| answered(runner, &format!("OK: {text}")));
            }
            let session = bench.session_id();
            edit(&mut bench, "whatwassaid");
            bench.wait("the next reply", |runner| answered(runner, "You said: one."));
            assert_eq!(bench.session_id(), session, "{}", agent.name());
            assert_eq!(bench.lines(), ["User: one", "Agent: OK: one", "User: whatwassaid", "Agent: You said: one."]);
        }
    }

    #[test]
    fn a_message_the_agent_cant_go_back_to_starts_a_fresh_session_told_of_the_chat() {
        // From before ACP, and one its conversation doesn't have.
        for (agent, checkpoint) in [
            (AgentKind::Claude, "5e2d9c1a-7b3f-4e8a-9c6d-1f0a2b3c4d5e"),
            (AgentKind::Codex, "01a23152-d8f2-72d0-b79f-4c9af42c163d"),
            (AgentKind::Claude, "acp:gone"),
            (AgentKind::Codex, "acp:gone"),
        ] {
            let mut bench = Bench::new(agent, "");
            for text in ["one", "two", "three"] {
                bench.send(text);
                bench.wait("the reply", |runner| answered(runner, &format!("OK: {text}")));
            }
            let session = bench.session_id();
            bench.runner.update(&mut bench.cx, |runner, _| {
                if let Item::User { rewind, .. } = &mut runner.transcript.items[2] {
                    *rewind = Some(Rewind::After(checkpoint.into()));
                }
            });
            edit(&mut bench, "two again");
            bench.wait("the fresh session's reply", |runner| {
                !runner.is_busy() && answered(runner, &format!("Carrying on after {}", agent.name()))
            });
            assert_ne!(bench.session_id(), session);
            let lines = bench.lines();
            assert_eq!(lines[..2], ["User: one", "Agent: OK: one"], "{lines:#?}");
            assert!(lines[2].contains("it couldn't go back to before that message"), "{lines:#?}");
            assert_eq!((lines[3].as_str(), lines.len()), ("User: two again", 5), "{lines:#?}");
            let handoff = bench.handoff();
            assert!(handoff.contains("User: one") && !handoff.contains("three"), "{handoff}");
            // It goes on from there as any other.
            bench.send("four");
            bench.wait("the next reply", |runner| answered(runner, "OK: four"));
        }
    }

    #[test]
    fn codex_goes_on_in_its_session_once_the_process_before_has_ended() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        bench.send("one");
        bench.wait("the reply", |runner| answered(runner, "OK: one"));
        let session = bench.session_id();
        bench.runner.update(&mut bench.cx, ThreadRunner::end_session);
        bench.send("whatwassaid");
        bench.wait("the next reply", |runner| answered(runner, "You said: one."));
        assert_eq!(bench.session_id(), session);
    }

    #[test]
    fn a_program_that_doesnt_start_is_said_once() {
        for agent in [AgentKind::Claude, AgentKind::Codex] {
            let mut bench = Bench::new(agent, "");
            bench.runner.update(&mut bench.cx, |runner, _| runner.agents[runner.active].path = "/bin/false".into());
            bench.send("one");
            bench.wait("the failure", |runner| runner.state() == ThreadState::Failed);
            // Nothing should follow, which can't be waited for.
            std::thread::sleep(Duration::from_millis(500));
            bench.cx.run_until_parked();
            let lines = bench.lines();
            assert_eq!(lines.iter().filter(|line| line.starts_with("Error")).count(), 1, "{lines:#?}");
            assert!(bench.read(ThreadRunner::can_retry));
        }
    }

    #[test]
    fn a_call_refused_on_codex_ends_the_turn_as_finished() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        bench.send("with permission");
        let asking = |runner: &ThreadRunner| {
            let id = runner.transcript.requests().next()?.id.clone();
            Some(runner.transcript.asking(&id)?.0)
        };
        bench.wait("the question", |runner| asking(runner).is_some());
        let index = bench.read(asking).unwrap();
        bench.runner.update(&mut bench.cx, |runner, cx| runner.answer(index, false, cx));
        bench.wait("the end", |runner| !runner.is_busy());
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        assert!(bench.read(|runner| !runner.is_interrupted() && !runner.can_retry()));
        bench.send("something else");
        bench.wait("the reply", |runner| answered(runner, "OK: something else"));
    }

    /// Every open thread of a real database that's still Claude Code's or Codex's goes on in its own
    /// session, with the stand-ins and in folders of the test's own, and an edit of an old message
    /// starts a fresh one: `AGENT_HUB_DB_COPY=<copy> cargo test --bin agent-hub open_threads_of_a_real --
    /// --ignored --nocapture`. On a copy, never the live one.
    #[test]
    #[ignore = "needs a copy of a real database"]
    fn open_threads_of_a_real_database_go_on_over_acp() {
        let path = PathBuf::from(std::env::var_os("AGENT_HUB_DB_COPY").expect("AGENT_HUB_DB_COPY names a copy"));
        let threads = ar_data::Hub::read_file(&path, thread_data::all).unwrap();
        let bots = ar_data::Hub::read_file(&path, ar_store::bots::all).unwrap();
        let mut counts = std::collections::BTreeMap::<&str, [usize; 2]>::new();
        for thread in threads {
            let meta = thread.meta;
            let (agent, session) = (meta.agent, meta.session_id.clone());
            if agent == AgentKind::Hub
                || meta.state == ThreadState::Done
                || session.is_none()
                || bots.iter().any(|bot| bot.thread == meta.id)
            {
                continue;
            }
            let items =
                ar_data::Hub::read_file(&path, |read| thread_data::transcript(read, &meta.id, 0..1_000_000_000))
                    .unwrap();
            let mut bench = Bench::new(agent, "");
            let agents = bench.read(|runner| runner.agents.clone());
            bench.runner.update(&mut bench.cx, |runner, _| {
                runner.id.clone_from(&meta.id);
                runner.transcript.items = items;
            });
            let meta = ThreadMeta {
                state: ThreadState::Idle,
                paused: None,
                retry: None,
                resume_on_start: false,
                workspace: None,
                session_folder: None,
                // A bot's is only read.
                participants: Participants::default(),
                ..meta
            };
            bench.reload(Some(meta), agents);
            bench.send("hello again");
            bench.wait("the reply", |runner| !runner.is_busy() && answered(runner, "OK: hello again"));
            assert_eq!(bench.session_id(), session);
            let [went_on, fresh] = counts.entry(agent.name()).or_default();
            *went_on += 1;
            // Its first message over ACP has a checkpoint of the old adapter before it.
            let at = bench.read(|runner| runner.transcript.last_message_index()).unwrap();
            if bench.runner.update(&mut bench.cx, |runner, cx| runner.rewind(at, cx)).is_some() {
                bench.send("hello instead");
                bench.wait("the reply", |runner| !runner.is_busy() && answered(runner, "Carrying on after"));
                assert_ne!(bench.session_id(), session);
                *fresh += 1;
            }
        }
        eprintln!("{counts:?} (went on in their session, started a fresh one on an edit)");
        assert!(!counts.is_empty());
    }

    #[test]
    fn a_thread_only_goes_on_between_turns_with_an_agent_and_model_that_are_there() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        // Nothing to carry on yet.
        assert!(bench.continue_with(&to(AgentKind::Codex), None).unwrap_err().contains("hasn't started"));
        bench.send("go slow");
        bench.wait("the turn", |runner| runner.transcript.busy && runner.transcript.session_id.is_some());
        assert!(bench.continue_with(&to(AgentKind::Codex), None).unwrap_err().contains("in a turn"));
        bench.runner.update(&mut bench.cx, ThreadRunner::stop);
        bench.wait("the turn to stop", |runner| !runner.transcript.busy);
        let session = bench.session_id();

        // A model the agent doesn't have, and an effort the model doesn't take.
        let sol = ModelOption {
            id: "gpt-6.2-sol".into(),
            model: None,
            name: "GPT-6.2-Sol".into(),
            efforts: vec!["low".into(), "high".into()],
            detail: None,
        };
        bench.catalog.update(&mut bench.cx, |catalog, _| {
            catalog.models.insert(AgentKind::Codex, vec![sol]);
        });
        let unknown = ContinueWith { model: Some("gpt-1".into()), ..to(AgentKind::Codex) };
        assert!(bench.continue_with(&unknown, None).unwrap_err().contains("has no model gpt-1"));
        let effort =
            ContinueWith { model: Some("gpt-6.2-sol".into()), effort: Some("max".into()), ..to(AgentKind::Codex) };
        assert!(bench.continue_with(&effort, None).unwrap_err().contains("not max"));
        // Refused, the thread is as it was.
        assert_eq!(bench.session_id(), session);
        assert_eq!(bench.read(ThreadRunner::agent_kind), Some(AgentKind::Claude));
        assert!(!bench.lines().iter().any(|line| line.starts_with("Continued with")));

        // Done, the operator's own thread reopens with their message, so that's what they're told.
        bench.runner.update(&mut bench.cx, ThreadRunner::mark_done);
        let refusal = bench.continue_with(&to(AgentKind::Codex), None).unwrap_err();
        assert!(refusal.contains("send it a message to reopen it"), "{refusal}");
    }

    #[test]
    fn the_folder_reads_as_git_says() {
        use ar_repo::files::{Changes, FileChange, WorkspaceInfo};
        let mut info = WorkspaceInfo {
            folder: "/work/demo/.codex/worktrees/notes".into(),
            root: Some("/work/demo/.codex/worktrees/notes".into()),
            worktree_of: Some("/work/demo".into()),
            branch: Some("notes".into()),
            base_branch: Some("main".into()),
        };
        let clean = folder_state(&info, &Changes::default());
        assert_eq!(
            clean,
            "/work/demo/.codex/worktrees/notes, a git worktree of /work/demo, on the branch notes\n\n\
             git status: nothing uncommitted, as Agent Hub last read it."
        );
        let mut changes = Changes::default();
        changes.files.push(FileChange {
            path: "NOTES.md".into(),
            kind: ar_repo::changes::ChangeKind::Modified,
            additions: 12,
            deletions: 3,
        });
        let dirty = folder_state(&info, &changes);
        assert!(dirty.contains("(1 files not committed):\nM NOTES.md | +12 -3"), "{dirty}");
        info.root = None;
        assert!(folder_state(&info, &changes).ends_with("It isn't in a git repository."));
    }

    /// The thread's line for a stopped turn, if its last item is one.
    fn stop_line(runner: &ThreadRunner) -> Option<String> {
        match runner.transcript.items.last() {
            Some(Item::Notice { text }) if text.starts_with("Stopped") => Some(text.clone()),
            _ => None,
        }
    }

    fn hubie(reason: &str) -> PausedBy {
        PausedBy { name: "Hubie".into(), reason: Some(reason.into()), operator: false }
    }

    #[test]
    fn another_thread_stops_a_running_turn_as_the_users_stop_does() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("go slow");
        bench.wait("the slow turn", |runner| {
            runner.transcript.busy && runner.transcript.items.iter().any(|item| matches!(item, Item::Agent { .. }))
        });
        let stopped =
            bench.runner.update(&mut bench.cx, |runner, cx| runner.stop_for("Hubie", Some("pausing all work"), cx));
        assert!(stopped);
        bench.wait("the turn to stop", |runner| !runner.transcript.busy);
        assert_eq!(bench.read(stop_line).as_deref(), Some("Stopped by Hubie: pausing all work"));
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        // It never got to the end of its slow reply.
        let said = bench.read(|runner| {
            runner
                .transcript
                .items
                .iter()
                .any(|item| matches!(item, Item::Agent { text, .. } if text.contains("step 39.")))
        });
        assert!(!said);
        // Nothing runs to stop now.
        assert!(!bench.runner.update(&mut bench.cx, |runner, cx| runner.stop_for("Hubie", None, cx)));

        // What waits is held, as after Stop, until a message from another thread lets it go.
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.deliver("after the stop".into(), Origin::Thread, cx);
            assert!(runner.is_held() && !runner.transcript.busy);
            runner.release_stopped(cx);
        });
        bench.wait("the next turn", |runner| answered(runner, "OK: after the stop"));
        // The session went on: the stop ended a turn, not the conversation.
        assert!(bench.session_id().is_some());
    }

    #[test]
    fn a_paused_ticket_thread_waits_until_it_is_resumed() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("go slow");
        bench.wait("the slow turn", |runner| runner.transcript.busy && runner.transcript.session_id.is_some());
        bench.runner.update(&mut bench.cx, |runner, cx| runner.pause_for(hubie("pausing all work"), None, cx));
        bench.wait("the turn to stop", |runner| !runner.transcript.busy);
        assert_eq!(bench.read(stop_line).as_deref(), Some("Stopped by Hubie: pausing all work"));
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Paused);
        let saved = bench.meta().paused.expect("saved paused");
        assert_eq!(
            (saved.label(), saved.interrupted, saved.until),
            ("Paused by Hubie: pausing all work".into(), true, None)
        );

        // Its task moving into development again, or a message, doesn't start it: they wait.
        let go_on = bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.deliver("Task t1 is in development again.".into(), Origin::Task, cx);
            runner.deliver("Are you there?".into(), Origin::Thread, cx);
            runner.release_stopped(cx);
            runner.check_pause(cx);
            runner.go_on_if_free(cx)
        });
        assert!(matches!(go_on, GoOn::Held { ref label, until: None } if label == "Paused by Hubie: pausing all work"));
        assert!(go_on.answer(now()).unwrap().contains("task_resume"));
        // Time passes, and nothing goes to the agent.
        std::thread::sleep(Duration::from_millis(300));
        bench.cx.run_until_parked();
        assert!(bench.read(|runner| !runner.transcript.busy && runner.pause().is_some()));
        assert!(
            !bench.lines().iter().any(|line| line.contains("Are you there?") || line.contains("in development again"))
        );
        assert_eq!(bench.read(|runner| runner.delivery.pending().count()), 2);

        // Resumed, its agent carries on where it left off, then gets what waited.
        assert!(bench.runner.update(&mut bench.cx, ThreadRunner::resume_pause));
        bench.wait("the agent to carry on", |runner| answered(runner, "OK: Your work was paused"));
        bench.wait("what waited", |runner| answered(runner, "Are you there?"));
        assert!(bench.read(|runner| runner.pause().is_none()));
        assert!(bench.meta().paused.is_none());
        assert_eq!(
            bench.read(|runner| runner
                .transcript
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::User { text, origin, .. } => AppPrompt::of(text, *origin),
                    _ => None,
                })
                .collect::<Vec<_>>()),
            [AppPrompt::Resumed]
        );
        // Nothing to resume now.
        assert!(!bench.runner.update(&mut bench.cx, ThreadRunner::resume_pause));
    }

    #[test]
    fn a_turn_paused_and_resumed_at_once_carries_on() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("go slow");
        bench.wait("the slow turn", |runner| runner.transcript.busy && runner.transcript.session_id.is_some());
        // Resumed before the agent has taken the stop.
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.pause_for(PausedBy::operator(), None, cx);
            assert!(runner.resume_pause(cx));
        });
        bench.wait("the agent to carry on", |runner| answered(runner, "OK: Your work was paused"));
        // The operator's pause stops it as their Stop does.
        let stopped = |item: &Item| matches!(item, Item::Notice { text } if text == "Stopped");
        assert!(bench.read(|runner| runner.transcript.items.iter().any(stopped)));
        assert!(bench.read(|runner| runner.pause().is_none()));
    }

    #[test]
    fn a_failed_turn_paused_while_it_waits_for_its_next_try_carries_on_when_resumed() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("write the notes");
        bench.wait("the reply", |runner| answered(runner, "OK: write the notes"));
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.retry = Some(Retry { attempt: 1, at: now() + 3600, why: PassingError::SignIn });
            runner.pause_for(PausedBy::operator(), None, cx);
            assert_eq!(runner.state(), ThreadState::Paused);
            assert!(runner.resume_pause(cx));
        });
        bench.wait("the agent to carry on", |runner| answered(runner, "OK: Your work was paused"));
    }

    #[test]
    fn a_pause_with_a_time_goes_on_once_it_comes_and_a_usage_limit_doesnt_replace_it() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("write the notes");
        bench.wait("the reply", |runner| answered(runner, "OK: write the notes"));
        // Paused between turns: nothing was cut off.
        let until = now() + 3600;
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.pause_for(hubie("waiting on the release"), Some(until), cx);
            // A usage limit coming meanwhile leaves it as it is.
            runner.pause_for_limit(Some(until + 60), false, cx);
            runner.deliver("Then add the changelog.".into(), Origin::Task, cx);
        });
        let pause = bench.read(|runner| runner.pause().cloned()).unwrap();
        assert_eq!((pause.until, pause.interrupted, pause.is_limit()), (Some(until), false, false));
        assert!(bench.read(|runner| runner.resume_timer.is_some()));
        // Its time comes (as the timer finds it).
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.pause.as_mut().unwrap().until = Some(now());
            runner.check_pause(cx);
        });
        bench.wait("what waited", |runner| answered(runner, "OK: Then add the changelog."));
        assert!(bench.read(|runner| runner.pause().is_none()));
        // Not cut off, so not told to carry on.
        assert!(!bench.lines().iter().any(|line| line.contains("Your work was paused")));
    }

    /// Whether the agent ever got to the end of its slow reply.
    fn finished_slowly(runner: &ThreadRunner) -> bool {
        runner.transcript.items.iter().any(|item| matches!(item, Item::Agent { text, .. } if text.contains("step 39.")))
    }

    #[test]
    fn a_codex_ticket_paused_and_resumed_before_codex_stops_carries_on() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        bench.send("go slow");
        bench.wait("the slow turn", |runner| {
            runner.transcript.busy && runner.transcript.items.iter().any(|item| matches!(item, Item::Agent { .. }))
        });
        // Paused and resumed at once, before Codex answers the interrupt.
        let resumed = bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.pause_for(hubie("pausing all work"), None, cx);
            runner.deliver("Then add the changelog.".into(), Origin::Task, cx);
            runner.resume_pause(cx)
        });
        assert!(resumed);
        // The interrupted turn's end doesn't hold it again: the agent carries on, then gets what waited.
        bench.wait("the agent to carry on", |runner| answered(runner, "OK: Your work was paused"));
        bench.wait("what waited", |runner| answered(runner, "OK: Then add the changelog."));
        assert!(bench.read(|runner| runner.pause().is_none() && !runner.is_held()));
        assert!(!bench.read(finished_slowly));
        // The stop's line, then the agent told to carry on.
        let (stopped, carried_on) = bench.read(|runner| {
            let items = &runner.transcript.items;
            let at = |which: &dyn Fn(&Item) -> bool| items.iter().position(which);
            (
                at(&|item| matches!(item, Item::Notice { text } if text == "Stopped by Hubie: pausing all work")),
                at(&|item| matches!(item, Item::User { text, .. } if text.starts_with("Your work was paused"))),
            )
        });
        assert!(
            stopped.is_some_and(|stopped| carried_on.is_some_and(|carried| stopped < carried)),
            "{:#?}",
            bench.lines()
        );
        // Nothing left to resume.
        assert!(!bench.runner.update(&mut bench.cx, ThreadRunner::resume_pause));
    }

    #[test]
    fn a_stop_right_after_a_message_is_sent_stops_its_turn() {
        // Codex says a turn's id only once it has started; Claude Code takes the stop after the message.
        for agent in [AgentKind::Codex, AgentKind::Claude] {
            let mut bench = Bench::new(agent, "");
            let stopped = bench.runner.update(&mut bench.cx, |runner, cx| {
                assert!(runner.send_user("go slow".into(), Vec::new(), Vec::new(), cx));
                runner.stop_for("Hubie", Some("pausing all work"), cx)
            });
            assert!(stopped, "{agent:?}");
            bench.wait("the turn to stop", |runner| !runner.transcript.busy);
            assert_eq!(bench.read(stop_line).as_deref(), Some("Stopped by Hubie: pausing all work"), "{agent:?}");
            assert!(!bench.read(finished_slowly), "{agent:?} went on after the stop");
            // The session goes on with the next message.
            bench.send("after the stop");
            bench.wait("the next turn", |runner| answered(runner, "OK: after the stop"));
        }
    }

    #[test]
    fn a_thread_someone_paused_doesnt_go_on_with_another_agent() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("go slow");
        bench.wait("the slow turn", |runner| runner.transcript.busy && runner.transcript.session_id.is_some());
        bench.runner.update(&mut bench.cx, |runner, cx| runner.pause_for(hubie("pausing all work"), None, cx));
        bench.wait("the turn to stop", |runner| !runner.transcript.busy);
        let session = bench.session_id();
        // Refused, changing nothing: the hold stays until it's resumed.
        let err = bench.continue_with(&to(AgentKind::Codex), None).unwrap_err();
        assert!(err.contains("Paused by Hubie: pausing all work") && err.contains("task_resume"), "{err}");
        let pause = bench.read(|runner| runner.pause().cloned()).expect("still paused");
        assert!(!pause.is_limit() && pause.interrupted);
        assert_eq!(bench.meta().agent, AgentKind::Claude);
        assert_eq!(bench.session_id(), session);
        assert!(!bench.lines().iter().any(|line| line.starts_with("Continued with")));
        // Resumed, it goes on with its own agent.
        assert!(bench.runner.update(&mut bench.cx, ThreadRunner::resume_pause));
        bench.wait("the agent to carry on", |runner| answered(runner, "OK: Your work was paused"));
    }

    #[test]
    fn an_agent_that_cant_start_leaves_the_thread_waiting_as_it_was() {
        let mut bench = Bench::new(AgentKind::Codex, "");
        bench.send("write the notes");
        bench.wait("Codex's reply", |runner| answered(runner, "OK: write the notes"));
        let codex_session = bench.session_id();
        bench.send("hit the limit");
        bench.wait("the pause", |runner| runner.pause().is_some() && !runner.transcript.busy);
        let paused = bench.read(|runner| runner.pause().cloned()).unwrap();
        bench.runner.update(&mut bench.cx, |runner, cx| {
            runner.deliver("Then add the changelog.".into(), Origin::Task, cx);
        });
        // Claude Code's program is gone: it can't be started.
        let gone = bench.folder.join("no-such-claude");
        bench.runner.update(&mut bench.cx, |runner, _| {
            runner.agents.iter_mut().find(|agent| agent.kind == AgentKind::Claude).unwrap().path = gone;
        });
        let err = bench.continue_with(&to(AgentKind::Claude), None).unwrap_err();
        assert!(err.starts_with("Claude Code couldn't start, so the thread stays with Codex as it was: "), "{err}");
        // Still Codex's, waiting for its limit with what waited, to resume its own session.
        assert_eq!(bench.read(|runner| runner.pause().cloned()), Some(paused));
        assert!(bench.read(|runner| runner.resume_timer.is_some()));
        let meta = bench.meta();
        assert_eq!((meta.agent, meta.state), (AgentKind::Codex, ThreadState::Paused));
        assert!(meta.paused.is_some());
        assert_eq!(bench.session_id(), codex_session);
        let waiting: Vec<(Origin, String)> =
            bench.read(|runner| runner.delivery.pending().map(|queued| (queued.origin, queued.text.clone())).collect());
        assert_eq!(waiting, [(Origin::Task, "Then add the changelog.".to_owned())]);
        assert!(bench.read(ThreadRunner::is_held));
        // No line says it changed hands; the error says why it didn't.
        let lines = bench.lines();
        assert!(!lines.iter().any(|line| line.starts_with("Continued with")), "{lines:#?}");
        assert!(lines.last().is_some_and(|line| line.starts_with("Error: ")), "{lines:#?}");
    }

    #[test]
    fn a_turn_that_lost_the_sign_in_race_is_tried_again_in_the_same_session() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _events = bench.cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(&bench.runner, move |_, event: &ThreadEvent, _| events.borrow_mut().push(event.clone()))
        });
        bench.send("refresh please");
        bench.wait("the retry", |runner| runner.state() == ThreadState::Retrying);
        // Its agent's process stays: it's the one that answers the retry (a new one wouldn't know it failed).
        assert!(bench.read(|runner| runner.session.is_some()));
        // Waiting to try again isn't failing, and says which try comes when.
        let retry = bench.read(ThreadRunner::retry_pending).expect("a retry");
        assert_eq!(retry.attempt, 1);
        assert!(retry.at >= now() + 30, "{retry:?}");
        assert_eq!(bench.meta().retry, Some(retry));
        assert!(!events.borrow().iter().any(|event| matches!(event, ThreadEvent::Failed { .. })));
        bench.runner.update(&mut bench.cx, ThreadRunner::retry_now);
        bench.wait("the thread to go on", |runner| answered(runner, "Back at it."));
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        assert_eq!(bench.meta().retry, None);
        // The first error shows once.
        let lines = bench.lines();
        assert_eq!(lines.iter().filter(|line| line.starts_with("Error: ")).count(), 1, "{lines:#?}");
        assert!(!events.borrow().iter().any(|event| matches!(event, ThreadEvent::Failed { .. })));
    }

    #[test]
    fn a_turn_that_keeps_failing_on_the_sign_in_fails_once_the_retries_are_used() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        let failed = std::rc::Rc::new(std::cell::RefCell::new(0));
        let _events = bench.cx.update(|cx| {
            let failed = failed.clone();
            cx.subscribe(&bench.runner, move |_, event: &ThreadEvent, _| {
                if matches!(event, ThreadEvent::Failed { .. }) {
                    *failed.borrow_mut() += 1;
                }
            })
        });
        bench.send("refresh always");
        for attempt in 1..=RETRY_ATTEMPTS {
            bench.wait("a retry", |runner| runner.retry_pending().is_some_and(|retry| retry.attempt == attempt));
            assert_eq!(*failed.borrow(), 0);
            bench.runner.update(&mut bench.cx, ThreadRunner::retry_now);
        }
        bench.wait("the failure", |runner| runner.state() == ThreadState::Failed);
        assert_eq!(*failed.borrow(), 1);
        assert!(bench.read(|runner| runner.retry_pending().is_none()));
        let lines = bench.lines();
        assert!(
            lines.last().is_some_and(|line| line.starts_with("Error: Failed to refresh OAuth token")),
            "{lines:#?}"
        );
    }

    #[test]
    fn stopping_a_retry_leaves_the_thread_failed() {
        let mut bench = Bench::new(AgentKind::Claude, "");
        bench.send("refresh please");
        bench.wait("the retry", |runner| runner.state() == ThreadState::Retrying);
        bench.runner.update(&mut bench.cx, ThreadRunner::stop_retry);
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Failed);
        assert_eq!(bench.meta().retry, None);
    }

    /// The network goes, or comes back, for the stand-in of Agent Hub's own agent.
    fn offline(bench: &Bench, gone: bool) {
        let file = bench.folder.join("offline");
        if gone { std::fs::write(file, "").unwrap() } else { std::fs::remove_file(file).unwrap() }
    }

    fn waits(runner: &ThreadRunner) -> bool {
        runner.retry_pending().is_some_and(|retry| retry.why == PassingError::Unreachable)
    }

    fn update<R>(bench: &mut Bench, act: impl FnOnce(&mut ThreadRunner, &mut Context<ThreadRunner>) -> R) -> R {
        bench.runner.update(&mut bench.cx, act)
    }

    const UNREACHED: &str = "Error: Couldn't reach the model's provider. Check the connection.";

    #[test]
    fn retry_shows_and_sends_the_message_once_with_its_images() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("one");
        bench.wait("the reply", |runner| answered(runner, "OK: one"));
        let picture = bench.folder.join("shot.png");
        std::fs::write(&picture, b"png").unwrap();
        let files = vec![bench.folder.join("notes.txt")];
        update(&mut bench, |runner, cx| {
            assert!(runner.send_user("fail with this".into(), files, vec![picture.clone()], cx));
        });
        for _ in 0..2 {
            bench.wait("the failure", |runner| runner.state() == ThreadState::Failed);
            assert!(bench.read(ThreadRunner::can_retry));
            update(&mut bench, ThreadRunner::retry);
        }
        bench.wait("the failure", |runner| runner.state() == ThreadState::Failed);
        assert_eq!(
            bench.lines(),
            ["User: one", "Agent: OK: one", "User: fail with this", "Error: The fake model failed"]
        );
        let log = std::fs::read_to_string(bench.folder.join("hub-prompts.jsonl")).unwrap();
        for line in log.lines().skip(1) {
            let prompt: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!((&prompt["before"], &prompt["images"]), (&serde_json::json!(["one", "OK: one"]), &1.into()));
            assert!(prompt["text"].as_str().unwrap().contains("notes.txt"), "{prompt}");
        }
        assert_eq!(log.lines().count(), 4);
        // Saved as it shows.
        reopen(&mut bench);
        assert_eq!(bench.lines().len(), 4);
        // Its files are only with the agent since: that goes on from what it has.
        update(&mut bench, ThreadRunner::retry);
        bench.wait("the agent to carry on", |runner| answered(runner, CARRY_ON_MESSAGE));
        assert_eq!(
            given(&bench).0,
            ["one", "OK: one", "fail with this\n\nAttached files:\n".to_owned().as_str()].map(|text| {
                if text.starts_with("fail") {
                    format!("{text}{}", bench.folder.join("notes.txt").display())
                } else {
                    text.to_owned()
                }
            })
        );
    }

    #[test]
    fn two_threads_wait_out_a_lost_network_and_both_go_on() {
        let mut benches = [Bench::new(AgentKind::Hub, ""), Bench::new(AgentKind::Hub, "")];
        // One in the middle of its work, one that hadn't started.
        benches[0].send("unplugged");
        offline(&benches[1], true);
        benches[1].send("hello");
        for bench in &mut benches {
            for attempt in 1..=6 {
                bench.wait("the wait", |runner| {
                    waits(runner) && runner.retry_pending().is_some_and(|retry| retry.attempt == attempt)
                });
                let at = bench.read(ThreadRunner::retry_pending).unwrap().at;
                assert!(at <= now() + 60);
                assert_eq!(bench.lines().last().map(String::as_str), Some(UNREACHED));
                assert_eq!(bench.lines().iter().filter(|line| *line == UNREACHED).count(), 1);
                update(bench, ThreadRunner::retry_now);
            }
            bench.wait("the wait", waits);
            offline(bench, false);
            // As the timer finds it.
            update(bench, |runner, cx| {
                runner.retry.as_mut().unwrap().at = now();
                runner.check_retry(cx);
            });
        }
        let [worked, fresh] = &mut benches;
        // Its work stays, and it was asked to carry on once.
        worked.wait("it to carry on", |runner| answered(runner, CARRY_ON_MESSAGE));
        let carried = format!("App: {CARRY_ON_MESSAGE}");
        assert_eq!(worked.lines(), ["User: unplugged", "Other", &carried, &format!("Agent: OK: {CARRY_ON_MESSAGE}")]);
        assert_eq!(given(worked).0, ["unplugged"]);
        fresh.wait("the reply", |runner| answered(runner, "OK: hello"));
        assert_eq!(fresh.lines(), ["User: hello", "Agent: OK: hello"]);
        assert_eq!(given(fresh).0, [""; 0]);
        assert_eq!(fresh.meta().retry, None);
    }

    #[test]
    fn stop_while_waiting_for_the_network_ends_the_turn_as_stopped() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        offline(&bench, true);
        bench.send("hello");
        bench.wait("the wait", waits);
        update(&mut bench, ThreadRunner::stop_retry);
        assert_eq!(bench.read(ThreadRunner::state), ThreadState::Idle);
        assert_eq!(bench.lines()[1..], [UNREACHED, "Other"]);
        // As after any stop: the app's messages wait, and Retry runs the turn again in its place.
        bench.deliver("later");
        assert!(bench.read(|runner| runner.is_held() && !runner.is_busy()));
        offline(&bench, false);
        update(&mut bench, ThreadRunner::retry);
        bench.wait("both replies", |runner| answered(runner, "OK: hello") && answered(runner, "OK: later"));
        assert_eq!(texts(&bench), ["hello", "hello", "later"]);
        assert_eq!(bench.lines()[..2], ["User: hello", "Agent: OK: hello"]);
    }

    #[test]
    fn a_wait_for_the_network_goes_on_after_a_restart() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        offline(&bench, true);
        bench.send("hello");
        bench.wait("the wait", waits);
        let retry = bench.read(ThreadRunner::retry_pending);
        reopen(&mut bench);
        assert_eq!((bench.read(ThreadRunner::state), bench.meta().retry), (ThreadState::Retrying, retry));
        offline(&bench, false);
        update(&mut bench, |runner, cx| {
            runner.retry.as_mut().unwrap().at = now();
            runner.check_retry(cx);
        });
        bench.wait("the reply", |runner| answered(runner, "OK: hello"));
        assert_eq!(bench.lines(), ["User: hello", "Agent: OK: hello"]);
        assert_eq!(given(&bench).0, [""; 0]);
    }

    #[test]
    fn a_provider_in_trouble_is_tried_again_a_few_times() {
        let mut bench = Bench::new(AgentKind::Hub, "");
        offline(&bench, true);
        bench.send("unavailable");
        bench.wait("the wait", waits);
        offline(&bench, false);
        update(&mut bench, ThreadRunner::retry_now);
        for attempt in 1..=RETRY_ATTEMPTS {
            bench.wait("a retry", |runner| {
                runner.retry_pending().is_some_and(|retry| (retry.why, retry.attempt) == (PassingError::Busy, attempt))
            });
            update(&mut bench, ThreadRunner::retry_now);
        }
        bench.wait("the failure", |runner| runner.state() == ThreadState::Failed);
        assert_eq!(bench.lines().len(), 2);
        let detail = bench.read(|runner| match runner.transcript.items.last() {
            Some(Item::Error { detail, .. }) => detail.clone(),
            _ => None,
        });
        assert!(detail.unwrap().contains("status 529"));
    }

    #[test]
    fn a_message_starts_a_failed_thread_and_not_a_stopped_paused_or_waiting_one() {
        // Failed, with something held: both go.
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("on go fail");
        bench.wait("the turn", |runner| runner.transcript.busy);
        bench.runner.update(&mut bench.cx, |runner, cx| runner.deliver("held one".into(), Origin::ReviewRound, cx));
        std::fs::write(bench.folder.join("go"), "").unwrap();
        bench.wait("the failure", |runner| runner.state() == ThreadState::Failed);
        assert!(bench.read(ThreadRunner::is_held));
        bench.deliver("go on");
        assert!(!bench.read(ThreadRunner::is_held));
        assert_eq!(bench.read(ThreadRunner::why_held), None);
        bench.wait("what was sent", |runner| answered(runner, "OK: go on"));
        assert_eq!(texts(&bench), ["on go fail", "held one", "go on"]);

        // Stopped: what the app sends waits.
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("slow");
        bench.wait("the turn to run", working);
        update(&mut bench, ThreadRunner::stop);
        bench.wait("the stop", |runner| !runner.transcript.busy);
        bench.deliver("go on");
        assert!(bench.read(|runner| runner.is_held() && !runner.is_busy()));
        assert!(bench.read(ThreadRunner::why_held).unwrap().contains("was stopped"));

        // Paused, also after its turn failed.
        let mut bench = Bench::new(AgentKind::Hub, "");
        bench.send("fail");
        bench.wait("the failure", |runner| runner.state() == ThreadState::Failed);
        update(&mut bench, |runner, cx| runner.pause_for(hubie("pausing all work"), None, cx));
        bench.deliver("go on");
        assert!(bench.read(|runner| runner.is_held() && !runner.is_busy()));
        assert!(matches!(update(&mut bench, ThreadRunner::go_on_if_free), GoOn::Held { .. }));

        // Waiting for the network: it goes with the next try, and whoever sent it is told.
        let mut bench = Bench::new(AgentKind::Hub, "");
        offline(&bench, true);
        bench.send("hello");
        bench.wait("the wait", waits);
        bench.deliver("go on");
        assert!(bench.read(|runner| waits(runner) && runner.is_held()));
        let why = bench.read(ThreadRunner::why_held).unwrap();
        assert!(why.contains("no connection") && why.contains("by itself"), "{why}");
        offline(&bench, false);
        update(&mut bench, ThreadRunner::retry_now);
        bench.wait("both", |runner| answered(runner, "OK: hello") && answered(runner, "OK: go on"));
    }

    #[test]
    fn the_retry_schedule_is_30_60_and_120_seconds_and_then_none() {
        for why in [PassingError::SignIn, PassingError::Busy] {
            assert_eq!([0, 1, 2, 3, 4].map(|n| retry_base(why, n)), [None, Some(30), Some(60), Some(120), None]);
        }
        // Up to 5 s more, by thread.
        for thread in ["a", "1a2993a0a34", "t86"] {
            let delay = retry_delay(PassingError::SignIn, 1, thread).unwrap().as_secs();
            assert!((30..=35).contains(&delay), "{delay}");
        }
        assert_eq!(retry_delay(PassingError::SignIn, 4, "a"), None);
        // Without a network it goes on for as long as it takes, at most a minute apart.
        let base = |attempt| retry_base(PassingError::Unreachable, attempt);
        assert_eq!([1, 2, 3, 4, 5, 6].map(base), [5, 10, 20, 40, 55, 55].map(Some));
        for thread in ["a", "1a2993a0a34", "t86"] {
            assert!(retry_delay(PassingError::Unreachable, u32::MAX, thread).unwrap().as_secs() <= 60);
        }
    }

    #[test]
    fn a_second_start_waits_for_the_first_to_reach_the_api_inside_the_sign_in_window() {
        let mut first = Bench::new(AgentKind::Claude, "");
        // The stored sign-in expires in a minute.
        first.cx.update(|cx| crate::sign_in::SignInGate::set_source(cx, |_| Some(now() + 60)));
        // One at a time: the next waits until the one before reached the API.
        first.cx.update(|cx| assert!(crate::sign_in::admit(AgentKind::Claude, cx)));
        first.cx.update(|cx| assert!(!crate::sign_in::admit(AgentKind::Claude, cx)));
        first.cx.update(|cx| assert!(crate::sign_in::closed(AgentKind::Claude, cx)));
        first.cx.update(|cx| crate::sign_in::reached_api(AgentKind::Claude, cx));
        first.cx.update(|cx| assert!(crate::sign_in::admit(AgentKind::Claude, cx)));
        // A thread that waits on a closed gate keeps its message, shows as working, and sends it once let go.
        first.cx.update(|cx| crate::sign_in::SignInGate::set_source(cx, |_| Some(now() + 60)));
        first.cx.update(|cx| assert!(crate::sign_in::admit(AgentKind::Claude, cx)));
        first.send("hello");
        assert_eq!(first.read(ThreadRunner::state), ThreadState::Running);
        assert!(first.read(|runner| !runner.gated_steps.is_empty() && runner.transcript.items.is_empty()));
        // Stop gives the message back to the queue, unsent.
        first.runner.update(&mut first.cx, ThreadRunner::stop);
        assert!(first.read(|runner| runner.gated_steps.is_empty()));
        assert_eq!(first.read(|runner| runner.waiting().len()), 1);
        // The gate opens (the sign-in was renewed): a message goes at once.
        first.cx.update(|cx| crate::sign_in::SignInGate::set_source(cx, |_| Some(now() + 8 * 3600)));
        first.send("again");
        first.wait("the reply", |runner| answered(runner, "OK: hello") || answered(runner, "OK: again"));
    }
}
