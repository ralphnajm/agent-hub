//! The main window once set up: the conversations (the bots and the
//! operator's chats in every repo) in a sidebar, and the open one beside it.
//!
//! Every thread opened keeps its own chat, and with it its agent's session,
//! so switching threads or repos never stops or mixes conversations.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions,
    Render, ScrollHandle, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};

use crate::agents;
use crate::clock::now_millis;
use crate::data::{self, Live};
use crate::pull_requests::{PullRequestEvent, PullRequests};
use crate::runner::{
    BotLink, ItemsChanged, MoveWorkspace, PassOn, SaveThread, SharedContext, TRANSCRIPT_PAGE, ThreadInit, ThreadRunner,
};
use crate::tasks::TaskBook;
use crate::ui::automations::SeenChanges;
use crate::ui::board::{Board, Rail};
use crate::ui::bot_settings::{AutomationForm, BotSettings};
use crate::ui::bots::BotForm;
use crate::ui::chat::ChatView;
use crate::ui::chat::VoiceSource;
use crate::ui::commands::{Shown, dispatched};
use crate::ui::conversation_history::history_header;
use crate::ui::copy_button::CopyFeedback;
use crate::ui::files::{FilesPanel, Folder, Folders};
use crate::ui::hover_card::HoverCards;
use crate::ui::icons::{IconName, icon};
use crate::ui::pages::Pages;
use crate::ui::repo_settings::RepoSettingsView;
use crate::ui::settings::{self as app_settings, Change, PageEvent, SettingsPage};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use crate::ui::status_bar::StatusBar;
use crate::ui::tickets_sidebar::TicketsPage;
use crate::ui::tickets_view::TicketScope;
use crate::ui::title_bar::{self, TitleBar};
use crate::ui::trail::Trails;
use crate::ui::{
    FocusComposer, NewThread, NextReview, NextThread, OpenSettings, OpenThread1, OpenThread2, OpenThread3, OpenThread4,
    OpenThread5, OpenThread6, OpenThread7, OpenThread8, OpenThread9, PreviousThread, QuickOpen, ShowShortcuts,
    StopTurn, ToggleSidebar, ToggleTerminal, VoiceInput,
};
use crate::ui::{places, sidebar};
use crate::update::{self, InstalledVersion};
use crate::usage::UsageBook;
use ar_agents::policy::ToolPolicy;
use ar_agents::{AgentKind, Capabilities, DetectedAgent, ModelOption, Provider, Readiness};
use ar_data::Actor;
use ar_data::Entity as _;
use ar_data::app_usage::{Command, How};
use ar_data::catalog::{AgentOffer, Asked, CatalogAction, RepoOffer};
use ar_profiles::Profile;
use ar_profiles::data::OperatorProfile;
use ar_store::bots::{Bot, BotStore};
use ar_store::git_data;
use ar_store::policy::PolicyStore;
use ar_store::settings::{self, Settings};
use ar_store::thread_data::{self, StoredThread, ThreadAction};
use ar_store::threads::{Draft, ThreadMeta, ThreadState, ThreadStore, TitleSource, Workspace, new_thread_id};
use ar_store::ui_state::{PageStep, RepoPick, SidebarState};
use ar_tasks::GitAuthor;
use ar_tasks::sync::ThreadEvent;
use ar_tools::ipc;

/// The models each agent offers and what it uses unless told otherwise,
/// asked once at startup so a thread can pick before its session starts.
#[derive(Debug, Default)]
pub struct Catalog {
    /// Whether each agent can be used, once checked.
    pub readiness: HashMap<AgentKind, Readiness>,
    pub models: HashMap<AgentKind, Vec<ModelOption>>,
    pub model: HashMap<AgentKind, String>,
    pub effort: HashMap<AgentKind, String>,
    /// The commands, skills and subagents each agent offers in a repo,
    /// before a thread's own session says.
    pub capabilities: HashMap<(AgentKind, PathBuf), Capabilities>,
    /// The agents there are to run on: those installed.
    pub installed: Vec<AgentKind>,
    /// The data it's filled from, kept running.
    live: Option<Following>,
}

/// The live queries a [`Catalog`] is filled from.
#[derive(Debug)]
pub struct Following {
    _agents: Entity<Live<Vec<AgentOffer>>>,
    _repos: Entity<Live<Vec<RepoOffer>>>,
}

impl Catalog {
    /// The catalog as the data layer has it (`ar_data::catalog`), following its changes.
    pub fn follow(cx: &mut App) -> Entity<Self> {
        let agents = Live::new(&[AgentOffer::KIND], data::all::<AgentOffer>, cx);
        let repos = Live::new(&[RepoOffer::KIND], data::all::<RepoOffer>, cx);
        cx.new(|cx| {
            cx.observe(&agents, |this: &mut Self, agents, cx| {
                this.fill_agents(agents.read(cx).get());
                cx.notify();
            })
            .detach();
            cx.observe(&repos, |this: &mut Self, repos, cx| {
                this.fill_repos(repos.read(cx).get());
                cx.notify();
            })
            .detach();
            let mut this = Self::default();
            this.fill_agents(agents.read(cx).get());
            this.fill_repos(repos.read(cx).get());
            this.live = Some(Following { _agents: agents.clone(), _repos: repos.clone() });
            this
        })
    }

    /// The models `agent` offers, as it last said.
    pub fn models_of(&self, agent: AgentKind) -> &[ModelOption] {
        self.models.get(&agent).map_or(&[], Vec::as_slice)
    }

    fn set_installed(&mut self, agents: &[DetectedAgent]) {
        self.installed = agents.iter().map(|agent| agent.kind).collect();
    }

    fn fill_agents(&mut self, offers: &[AgentOffer]) {
        for offer in offers {
            let agent = offer.agent;
            match &offer.readiness {
                Some(readiness) => self.readiness.insert(agent, readiness.clone()),
                None => self.readiness.remove(&agent),
            };
            self.models.insert(agent, offer.models.clone());
            match &offer.model {
                Some(model) => self.model.insert(agent, model.clone()),
                None => self.model.remove(&agent),
            };
            match &offer.effort {
                Some(effort) => self.effort.insert(agent, effort.clone()),
                None => self.effort.remove(&agent),
            };
        }
    }

    fn fill_repos(&mut self, offers: &[RepoOffer]) {
        self.capabilities =
            offers.iter().map(|offer| ((offer.agent, offer.repo.clone()), offer.capabilities.clone())).collect();
    }
}

/// How long a tool call that claimed a merge waits for the git connector's
/// check: less than the tool server waits for the app (10 s).
const MERGE_ANSWER_WAIT: Duration = Duration::from_secs(8);

pub struct WorkspaceView {
    /// The agents' installed versions, followed to detect them again.
    _installed: Entity<Live<Vec<InstalledVersion>>>,
    /// The agents the user enabled.
    pub(super) agents: Vec<DetectedAgent>,
    /// Every agent installed, enabled or not.
    pub(super) detected: Vec<DetectedAgent>,
    /// Counts the times the agents were to be detected again, so only the last finds them.
    detecting: u64,
    pub(super) workspace: Workspace,
    pub(super) store: ThreadStore,
    /// Every task, for every repo.
    pub(super) tasks: TaskBook,
    pub(super) ticket_copy: Entity<CopyFeedback>,
    /// What to change, being written for a plan sent back from its document's page.
    pub(super) sending_back: Option<super::task_plan::SendingBack>,
    /// What's new for the operator, and the section that lists it.
    pub(super) inbox: super::inbox::InboxPage,
    /// The tickets assigned to bots as last seen, to tell a bot of those newly assigned to it.
    pub(super) bot_assignments: BTreeMap<ar_tasks::TaskId, String>,
    /// The change log's position the threads were last read at, or changed here.
    threads_seq: i64,
    _threads: Entity<Live<ThreadsSnapshot>>,
    _bots: Entity<Live<Vec<Bot>>>,
    /// The worktrees' removals: what keeps a done ticket's is said on it, and they
    /// name the branches of those gone.
    pub(super) worktree_removals: Entity<Live<Vec<git_data::WorktreeRemoval>>>,
    /// Counts the times they were read.
    pub(super) removals_revision: u64,
    pub(super) automations: Entity<Live<Vec<ar_store::automations::StoredAutomation>>>,
    /// Gives the pull request or chat shown the keys when what had them is gone.
    _focus_lost: Subscription,
    /// The commands left running in the background that are waited on, followed while this is kept.
    _commands: Entity<Live<Vec<ar_store::processes::Process>>>,
    /// The row of a bot's Upcoming whose details are open, as `<bot>/<automation>`.
    pub(super) upcoming_popover: Option<String>,
    /// The reviews among them, as the chats show them.
    pub(super) reviews: Entity<PullRequests>,
    _review_feedback: Entity<Live<Vec<ar_tasks::review_delivery::Incoming>>>,
    /// The bots' posts with a reply of the user's that waits.
    waiting_replies: Entity<Live<Vec<ar_tasks::BotPost>>>,
    /// What the git connector found of the reviews' work, which merges follow.
    review_git: Entity<Live<ar_tasks::pull_request_git::Book>>,
    /// The merge claim the tool call being answered made (its id), if it made one.
    pub(super) claimed: Option<String>,
    /// The answers of tool calls that claimed a merge, waiting on the git
    /// connector's check (for [`MERGE_ANSWER_WAIT`] at most).
    /// By claim id: a corrected claim about the same work has its own.
    pub(super) merge_answers: Vec<(String, async_channel::Sender<ipc::Response>)>,
    pub(super) settings: Settings,
    pub(super) window: gpui::AnyWindowHandle,
    /// The sidebar's state, kept with the UI state.
    pub(super) sidebar: SidebarState,
    pub(super) history: super::conversation_history::History,
    /// The chat whose name is being edited in Conversations.
    pub(super) renaming_chat: Option<super::conversations::ChatRenaming>,
    pub(super) sidebar_scroll: BTreeMap<Rail, ScrollHandle>,
    pub(super) catalog: Entity<Catalog>,
    /// The threads at work or opened so far, by thread id.
    pub(super) runners: HashMap<String, Entity<ThreadRunner>>,
    /// The chats of the threads opened so far, by thread id.
    pub(super) chats: HashMap<String, Entity<ChatView>>,
    policies: PolicyStore,
    /// Which threads watch which, and the replies threads wait for.
    pub(super) links: ar_store::links::LinkStore,
    /// The messages threads sent each other lately, against endless back and forth.
    pub(super) link_guard: ar_store::links::Guard,
    /// Each repo's "Always allow" rules, shared by its sessions.
    policy: HashMap<PathBuf, ToolPolicy>,
    /// The thread open in each repo.
    pub(super) open: HashMap<PathBuf, String>,
    /// The workspace folders threads work in, shared by the threads in the same one.
    pub(super) folders: Folders,
    /// Each repo's file tree and open file in Repos, once shown.
    pub(super) repo_files: HashMap<PathBuf, Entity<FilesPanel>>,
    /// Each repo's history panel in Repos, once shown.
    pub(super) repo_history: HashMap<PathBuf, Entity<super::repo_history::RepoHistory>>,
    /// Each repo's open commit diff in Repos, once shown.
    pub(super) repo_diffs: HashMap<PathBuf, Entity<super::repo_diff::RepoDiff>>,
    /// Each repo's settings tab in Repos, once shown.
    pub(super) repo_settings_tabs: HashMap<PathBuf, Entity<RepoSettingsView>>,
    /// The tabs of the repo open in Repos, which the arrows move between.
    pub(super) repo_tab_keys: gpui::FocusHandle,
    /// Each repo's commit graph in Repos, once shown.
    pub(super) repo_graphs: HashMap<PathBuf, Entity<super::repo_graph::RepoGraph>>,
    /// The branch dropdown in Repos' header while it's open, and the repo it's of.
    pub(super) branch_picker: Option<(PathBuf, Entity<super::repo_branches::PickerList>)>,
    /// The commit picked in each, shown beside it.
    pub(super) repo_commits: HashMap<PathBuf, Entity<super::repo_commit::RepoCommit>>,
    /// What isn't committed in each, shown beside it.
    pub(super) repo_workings: HashMap<PathBuf, Entity<super::repo_working::RepoWorking>>,
    /// The document library: its tree in the sidebar and the document open.
    pub(super) documents: Entity<super::documents::Documents>,
    /// The pages open over each section's own, and what they were opened from.
    pub(super) trails: Trails,
    /// Their live state.
    pub(super) pages: Pages,
    /// A held Escape goes back only one of them.
    _held_escape: Subscription,
    /// Where the agents' tool server reaches the app, while it listens.
    app_socket: Option<(PathBuf, ipc::Listener)>,
    /// Where the app's own requests go, answered as those from the socket are.
    app_requests: Option<async_channel::Sender<ipc::Incoming>>,
    /// The bots whose thread is paused now: their scripts stopped, and script automations wait.
    pub(super) paused_bots: HashSet<String>,
    /// Script runs asked for while their bot was paused, as (bot, automation): they start on resume.
    pub(super) held_runs: Vec<(String, String)>,
    /// Runs the automations whose events are ready next.
    pub(super) events_timer: Option<gpui::Task<()>>,
    /// The failed script runs their bots haven't been told of yet, followed to tell them.
    _script_failures: Entity<Live<Vec<(String, String, String)>>>,
    /// The automations held at their limit of runs an hour, as `<bot>/<id>`.
    pub(super) limited_automations: Entity<Live<BTreeSet<String>>>,
    /// What each thread and chat is listened to with, by thread id.
    pub(super) subscriptions: HashMap<String, Vec<Subscription>>,
    /// A repo's settings, shown instead of its thread while open.
    pub(super) repo_settings: Option<Entity<RepoSettingsView>>,
    /// The app's settings, shown in the main area while open.
    pub(super) app_settings: Option<Entity<SettingsPage>>,
    /// What the settings page asks, while it's open.
    pub(super) app_settings_events: Option<Subscription>,
    /// Who the operator is and who made commits, as the profile connector resolves them.
    _people: People,
    /// The operator's profile in the open repo, for the rail's avatar.
    pub(super) operator: Option<(PathBuf, Profile)>,
    /// The Tasks side: the board, its views and the open task.
    pub(super) board: Board,
    pub(super) linear_connection: Entity<Live<Option<ar_tasks::Connection>>>,
    /// The accounts and addresses that are the user's whatever they say of who is who.
    pub(super) own_identities: Entity<Live<BTreeSet<ar_tasks::people::matching::Identity>>>,
    _linear_notices: gpui::Task<()>,
    _github_notices: gpui::Task<()>,
    pub(super) bot_store: BotStore,
    /// Every bot, by name.
    pub(super) bots: Vec<Bot>,
    /// Threads whose agent was sent the operator's comment on its task in
    /// review: the turn it starts answers it, and leaves the task in review.
    pub(super) answering_comments: HashSet<String>,
    /// The deleted bots in the trash, for the threads they started.
    pub(super) deleted_bots: Vec<Bot>,
    /// The Bots side's main area, which takes Delete for the bot it shows.
    pub(super) bot_focus: gpui::FocusHandle,
    /// The window's content, which takes the keys when nothing on screen does.
    pub(super) root_focus: gpui::FocusHandle,
    /// The repo whose graph was on screen when the window last drew.
    pub(super) graph_with_keys: Option<PathBuf>,
    /// The bot shown on the Bots side.
    pub(super) open_bot_id: Option<String>,
    /// The panel of the open bot's sessions at work, above its message box.
    pub(super) running: super::running_tasks::RunningPanel,
    /// A bot being made.
    pub(super) bot_form: Option<BotForm>,
    /// The bot settings open in the main area.
    pub(super) bot_settings: Option<BotSettings>,
    /// What the bots' file watchers saw changed last, by repo.
    pub(super) seen_changes: SeenChanges,
    /// The folders the bots' file watchers look at, held while they do.
    pub(super) watched_folders: Vec<Entity<Folder>>,
    /// An automation being added or changed in a bot's settings.
    pub(super) automation_form: Option<AutomationForm>,
    /// The bar along the bottom: the agents' usage.
    status_bar: Entity<StatusBar>,
    /// The terminals' panel, below the main area while it shows.
    terminals: Entity<super::terminal::TerminalPanel>,
    /// The card a link shows while the pointer rests on it.
    hover_cards: Entity<HoverCards>,
    pub(super) lightbox: Entity<super::lightbox::Lightbox>,
    /// The global search, over every screen while open.
    pub(super) quick_open: Entity<super::quick_open::QuickOpen>,
    /// The bots the operator was told can't take what their threads ask, until they can.
    pub(super) unavailable_told: HashSet<String>,
    /// The Reviews screen's screens and keys.
    pub(super) reviews_page: super::pull_requests_page::PullRequestsPage,
    pub(super) projects_page: super::projects_page::ProjectsPage,
    /// What was on screen as the window last drew, to count what's opened.
    pub(super) shown: Option<Shown>,
}

/// Where a repo just added shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Added {
    /// In Conversations, its chat open.
    Open,
    /// As where the new chat works.
    NewChat,
    /// In Repos, its overview open.
    Repos,
}

impl WorkspaceView {
    /// `detected` are the agents installed; `repo` is the folder the app was opened on, if any.
    /// Writes what a document pane has typed in a ticket's plan through the ticket's rules.
    pub(super) fn watch_doc_pane(
        pane: &Entity<super::documents::DocPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(pane, window, |this, pane, event: &super::documents::DocPaneEvent, _, cx| {
            let super::documents::DocPaneEvent::WritePlan { task, text } = event;
            let op = ar_tasks::Op::WritePlan { id: *task, text: text.clone(), note: None };
            if this.task_op(op, cx).is_none() {
                pane.update(cx, super::documents::DocPane::plan_refused);
            }
        })
        .detach();
    }

    pub fn new(
        detected: Vec<DetectedAgent>,
        settings: Settings,
        repo: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let agents = offered(&detected);
        let mut workspace = Workspace::new(settings.repos.clone(), settings.start_repo());
        let explicit = repo.is_some();
        let to_add = repo.filter(|repo| {
            if workspace.repos().contains(repo) {
                workspace.select(repo);
                false
            } else {
                true
            }
        });
        if !explicit
            && let Some((repo, _)) = places::store().read(|state| state.chat.clone())
            && workspace.has_chats(&repo)
        {
            // The chat open last, in whichever repo.
            workspace.select(&repo);
        }
        let catalog = Catalog::follow(cx);
        catalog.update(cx, |catalog, _| catalog.set_installed(&agents));
        let reviews = cx.new(PullRequests::new);
        let tasks = TaskBook::new(cx);
        // The threads of every repo, as the data layer has them; the sidebar reads them.
        let threads = Live::new(thread_data::KINDS, threads_snapshot, cx);
        workspace.set_all(threads.read(cx).get().1.clone());
        let threads_seq = threads.read(cx).get().0;
        // The bots and their automations, as the data layer has them: the bot
        // list, its settings, the Workers and automations views follow.
        let bots = Live::new(&[<Bot as ar_data::Entity>::KIND], ar_store::bots::all, cx);
        crate::bot_keys::sync(&ar_store::bots::in_use(bots.read(cx).get()));
        let faces = BotStore::new(data::hub(cx), settings::bots_dir(), settings::bots_trash_dir());
        let known = bots.read(cx).get().clone();
        crate::ui::avatar::follow_bots(&known, &faces, cx);
        cx.observe(&bots, |this: &mut Self, bots, cx| {
            let all = bots.read(cx).get().clone();
            crate::ui::avatar::follow_bots(&all, &this.bot_store, cx);
            this.bots = ar_store::bots::in_use(&all);
            crate::bot_keys::sync(&this.bots);
            this.deleted_bots = ar_store::bots::in_trash(&all);
            // One given another agent, or restored, may take what waits on it now.
            this.route_waiting(cx);
            this.bots_changed(cx);
        })
        .detach();
        let automations = Live::new(ar_store::automations::KINDS, ar_store::automations::all, cx);
        let limited_automations = Live::new(
            &[<ar_store::automation_pending::Pending as ar_data::Entity>::KIND],
            ar_store::automation_pending::limited,
            cx,
        );
        // An event came for an automation, such as with a pull, or one ran.
        cx.observe(&limited_automations, |this: &mut Self, _, cx| {
            this.time_events(cx);
            cx.notify();
        })
        .detach();
        let people = follow_people(cx);
        cx.observe(&automations, |this: &mut Self, _, cx| this.bots_changed(cx)).detach();
        // An agent updated while the app is open, by it or by hand.
        let installed = Live::new(&[InstalledVersion::KIND], data::all::<InstalledVersion>, cx);
        cx.observe(&installed, |this: &mut Self, installed, cx| {
            if update::outdated(installed.read(cx).get(), &this.detected) {
                this.detect_agents(Duration::ZERO, cx);
            }
        })
        .detach();
        let script_failures = Live::new(ar_store::automations::KINDS, ar_store::automations::pending_notices, cx);
        // Such as the box of the chat a new one replaced: a click right after New chat, before it's drawn,
        // still lands there, and what's typed next would go nowhere.
        let focus_lost = cx.on_focus_lost(window, |this: &mut Self, window, cx| {
            if window.focused(cx).is_none() {
                return;
            }
            // Or the box for what to change in a plan, sent back from the inbox: the list has the keys then,
            // as the next one would be typed into the plan.
            if this.on_entry() && matches!(this.page_on_top(), Some(PageStep::Document { .. })) {
                this.focus_inbox(window, cx);
                return;
            }
            // Or the button that collapsed a pull request's file, which is another once it did.
            if let Some(review) = this.review_page().cloned() {
                review.update(cx, |review, cx| review.focus(window, cx));
            } else {
                this.focus_main(window, cx);
            }
        });
        let commands = Live::new(ar_store::processes::KINDS, ar_store::processes::background, cx);
        cx.observe(&commands, |this: &mut Self, commands, cx| {
            let commands = commands.read(cx).get().clone();
            this.follow_commands(&commands, cx);
            cx.notify();
        })
        .detach();
        cx.observe(&script_failures, |this: &mut Self, _, cx| {
            // A script that failed since is told to its bot, once.
            this.tell_script_failures(cx);
        })
        .detach();
        cx.observe(&threads, |this: &mut Self, threads, cx| {
            let (seq, threads) = threads.read(cx).get().clone();
            // A read from before a change made here doesn't take its place.
            if seq >= this.threads_seq {
                this.threads_seq = seq;
                this.workspace.set_all(threads);
                this.sync_runner_titles(cx);
                this.drop_gone(cx);
                // A thread done: its worktree can go.
                this.remove_done_worktrees(cx);
                cx.notify();
            }
        })
        .detach();
        let worktree_removals =
            Live::new(&[<git_data::WorktreeRemoval as ar_data::Entity>::KIND], git_data::removals, cx);
        cx.observe(&worktree_removals, |this: &mut Self, _, cx| {
            this.removals_revision += 1;
            this.remove_done_worktrees(cx);
            cx.notify();
        })
        .detach();
        cx.observe(tasks.live(), |this: &mut Self, live, cx| {
            if this.tasks.follow(live.read(cx).get()) {
                this.tasks_followed(cx);
                // A ticket done or cancelled settles its thread's work.
                this.remove_done_worktrees(cx);
            }
        })
        .detach();
        cx.subscribe_in(&reviews, window, |this: &mut Self, _, event: &PullRequestEvent, window, cx| {
            this.answer_review(event, window, cx);
        })
        .detach();
        if let Some(changes) = app_settings::changes(cx) {
            cx.subscribe(&changes, |this: &mut Self, _, change: &Change, cx| this.settings_changed(change, cx))
                .detach();
        }
        let review_feedback = Live::new(
            &[<ar_tasks::review_delivery::Incoming as ar_data::Entity>::KIND],
            ar_tasks::review_delivery::incoming,
            cx,
        );
        let waiting_replies = Live::new(ar_tasks::bot_posts::KINDS, ar_tasks::bot_posts::waiting, cx);
        cx.observe(&waiting_replies, |this: &mut Self, posts, cx| {
            let posts = posts.read(cx).get().clone();
            this.deliver_inbox_replies(&posts, cx);
        })
        .detach();
        let review_git = Live::new(ar_tasks::pull_request_git::KINDS, ar_tasks::pull_request_git::book, cx);
        cx.observe(&review_git, |this: &mut Self, book, cx| {
            let book = book.read(cx).get().clone();
            this.follow_review_git(&book, cx);
        })
        .detach();
        cx.observe(&review_feedback, |this: &mut Self, incoming, cx| {
            let incoming = incoming.read(cx).get().clone();
            this.receive_review_feedback(&incoming, cx);
        })
        .detach();
        let mut sidebar = places::store().read(|state| state.sidebar.clone());
        if !starts_at_last() {
            // The inbox is where the user starts, with the entry last open; the other sections keep their places.
            sidebar.section = Rail::Inbox;
            sidebar.history_open = false;
        }
        let history = super::conversation_history::History::new(&sidebar.history_query, window, cx);
        let review_history_query = sidebar.review_history_query.clone();
        // The plans' usage, from disk at once, then read again in the background.
        UsageBook::init(agents.clone(), cx);
        // Signing in to ChatGPT, or the sign-in running out, changes what Hub offers and reads.
        let sign_in = crate::chatgpt::changes(cx);
        cx.observe(&sign_in, |this: &mut Self, _, cx| this.ask_again(Provider::ChatGpt, &[AgentKind::Hub], cx))
            .detach();
        // Claude Code's sign-in is its own and Hub's.
        let claude_sign_in = super::subscriptions::global(cx);
        cx.subscribe(&claude_sign_in, |this: &mut Self, _, _: &super::subscriptions::SignInChanged, cx| {
            this.ask_again(Provider::Claude, &[AgentKind::Claude, AgentKind::Hub], cx);
        })
        .detach();
        let status_bar = cx.new(StatusBar::new);
        let terminals = cx.new(super::terminal::TerminalPanel::new);
        super::terminal::register(&terminals, cx);
        cx.observe(&terminals, |_, _, cx| cx.notify()).detach();
        // The keys go back to the screen when the terminals hide with them.
        cx.subscribe_in(&terminals, window, |this, _, super::terminal::PanelEvent::Left, window, cx| {
            this.focus_main(window, cx);
        })
        .detach();
        let hover_cards = HoverCards::install(cx.entity().downgrade(), cx);
        let documents = cx.new(|cx| super::documents::Documents::new(&sidebar, cx));
        cx.observe(&documents, |this, _, cx| {
            this.follow_document(cx);
            this.drop_gone(cx);
            cx.notify();
        })
        .detach();
        cx.subscribe(&documents, |this, _, event: &super::documents::DocumentsEvent, cx| {
            let super::documents::DocumentsEvent::Picked = event;
            this.picked_document(cx);
        })
        .detach();
        let quick_open = cx.new(|cx| super::quick_open::QuickOpen::new(window, cx));
        cx.subscribe_in(&quick_open, window, |this, _, event: &super::quick_open::QuickOpenEvent, window, cx| {
            this.open_found(event, window, cx);
        })
        .detach();
        let pane = documents.read(cx).pane.clone();
        Self::watch_doc_pane(&pane, window, cx);
        // What's typed in a document is saved before the window goes (the app quitting does the same).
        window.on_window_should_close(cx, |_, cx| {
            super::documents::flush_all(cx);
            true
        });
        let linear_connection = Live::new(
            &[<ar_tasks::Connection as ar_data::Entity>::KIND],
            |read| ar_tasks::connection::connection(read, ar_tasks::Host::Linear),
            cx,
        );
        cx.observe(&linear_connection, |_, _, cx| cx.notify()).detach();
        let pages = Pages::default();
        let held_escape = pages.watch_escape(cx);
        let mut this = Self {
            status_bar,
            terminals,
            hover_cards,
            lightbox: cx.new(super::lightbox::Lightbox::new),
            quick_open,
            agents,
            detected,
            detecting: 0,
            workspace,
            store: ThreadStore::new(settings::threads_dir()),
            inbox: super::inbox::InboxPage::new(cx),
            bot_assignments: ar_tasks::sync::bot_assignments(tasks.tasks()),
            tasks,
            ticket_copy: CopyFeedback::new(cx),
            sending_back: None,
            threads_seq,
            _threads: threads,
            _bots: bots,
            worktree_removals,
            removals_revision: 0,
            automations,
            _focus_lost: focus_lost,
            _commands: commands,
            upcoming_popover: None,
            reviews,
            _review_feedback: review_feedback.clone(),
            waiting_replies: waiting_replies.clone(),
            review_git,
            claimed: None,
            merge_answers: Vec::new(),
            settings,
            window: window.window_handle(),
            sidebar,
            history,
            renaming_chat: None,
            sidebar_scroll: sidebar::scroll_handles(),
            catalog,
            runners: HashMap::new(),
            chats: HashMap::new(),
            policies: PolicyStore::new(data::hub(cx)),
            links: ar_store::links::LinkStore::new(data::hub(cx)),
            link_guard: ar_store::links::Guard::default(),
            policy: HashMap::new(),
            open: HashMap::new(),
            folders: Folders::default(),
            repo_files: HashMap::new(),
            repo_history: HashMap::new(),
            repo_diffs: HashMap::new(),
            repo_settings_tabs: HashMap::new(),
            repo_tab_keys: cx.focus_handle(),
            repo_graphs: HashMap::new(),
            branch_picker: None,
            repo_commits: HashMap::new(),
            repo_workings: HashMap::new(),
            documents,
            trails: Trails::new(places::store().read(|state| state.trails.clone())),
            pages,
            _held_escape: held_escape,
            app_socket: None,
            app_requests: None,
            paused_bots: HashSet::new(),
            held_runs: Vec::new(),
            events_timer: None,
            _script_failures: script_failures,
            limited_automations,
            subscriptions: HashMap::new(),
            repo_settings: None,
            app_settings: None,
            app_settings_events: None,
            _people: people,
            _installed: installed,
            operator: None,
            board: Board::new(),
            linear_connection,
            own_identities: Live::new(ar_tasks::people::by_hand::OWN_KINDS, ar_tasks::people::by_hand::own, cx),
            _linear_notices: super::linear_sync::watch(cx),
            _github_notices: super::github_sync::watch(cx),
            bot_store: BotStore::new(data::hub(cx), settings::bots_dir(), settings::bots_trash_dir()),
            bots: BotStore::new(data::hub(cx), settings::bots_dir(), settings::bots_trash_dir()).list(),
            answering_comments: HashSet::new(),
            deleted_bots: Vec::new(),
            bot_focus: cx.focus_handle(),
            root_focus: cx.focus_handle(),
            graph_with_keys: None,
            open_bot_id: None,
            running: super::running_tasks::RunningPanel::new(cx),
            bot_form: None,
            bot_settings: None,
            seen_changes: SeenChanges::default(),
            watched_folders: Vec::new(),
            automation_form: None,
            unavailable_told: HashSet::new(),
            reviews_page: super::pull_requests_page::PullRequestsPage::new(&review_history_query, window, cx),
            projects_page: super::projects_page::ProjectsPage::new(cx),
            shown: None,
        };
        this.show_tickets(TicketScope::All, window, cx);
        this.tasks_changed(cx);
        // What the git connector found while the app was closed.
        let book = this.review_git.read(cx).get().clone();
        this.follow_review_git(&book, cx);
        // Who's who, for the faces the views show.
        look_up_operators(this.workspace.repos(), cx);
        this.ask_models(cx);
        this.listen(cx);
        this.purge_deleted_bots(cx);
        if let Some(active) = this.workspace.active().map(Path::to_path_buf) {
            this.show_repo(&active, window, cx);
            this.offer_repo_init(&active, window, cx);
            this.restore_places(window, cx);
            this.restore_new_task(window, cx);
            // A test hook for screenshots, which can't click: open the thread `AR_TEST_THREAD`.
            #[cfg(debug_assertions)]
            if let Ok(id) = std::env::var("AR_TEST_THREAD") {
                this.open_thread(&active, &id, window, cx);
            }
            #[cfg(debug_assertions)]
            this.test_task(window, cx);
            #[cfg(debug_assertions)]
            this.test_review(window, cx);
            #[cfg(debug_assertions)]
            this.test_places(&active, window, cx);
            #[cfg(debug_assertions)]
            this.test_task_delete(window, cx);
            #[cfg(debug_assertions)]
            this.test_task_filters(window, cx);
            #[cfg(debug_assertions)]
            this.test_task_page(window, cx);
        }
        // The bot shown in the chat's place, if one was.
        if let Some(id) = places::store().read(|state| state.bot.clone()) {
            this.restore_bot(&id, window, cx);
        }
        #[cfg(debug_assertions)]
        this.test_bot_delete(window, cx);
        // A test hook for screenshots: made-up usage, Codex limited.
        #[cfg(debug_assertions)]
        if std::env::var_os("AR_TEST_USAGE").is_some() {
            crate::usage::test_usage(cx);
        }
        if this.rail() == Rail::Settings {
            this.ensure_app_settings(window, cx);
        }
        this.restore_repos(cx);
        // A test hook for screenshots: open the settings on the tab `AR_TEST_SETTINGS`.
        #[cfg(debug_assertions)]
        if let Ok(tab) = std::env::var("AR_TEST_SETTINGS") {
            this.open_app_settings(window, cx);
            if let Some(page) = this.app_settings.clone() {
                page.update(cx, |page, cx| page.test_hook(&tab, window, cx));
            }
        }
        // What was open and is gone since leaves the paths, and the page shown takes the keys.
        this.follow_document(cx);
        this.drop_gone(cx);
        this.prepare_page(window, cx);
        if this.rail() == Rail::Inbox {
            this.leave_reply_in_inbox(cx);
            this.show_inbox(window, cx);
        } else if this.page_on_top().is_some() || this.sidebar.history_open || this.review_history_showing() {
            this.focus_main(window, cx);
        }
        this.take_over_from_gone_bots(cx);
        this.resume_waiting(cx);
        this.route_waiting(cx);
        this.tell_script_failures(cx);
        // The commands that ran when the app quit are told of now.
        let commands = data::database().read(ar_store::processes::background).unwrap_or_default();
        this.follow_commands(&commands, cx);
        this.resume_interrupted(cx);
        this.receive_review_feedback(&review_feedback.read(cx).get().clone(), cx);
        this.deliver_inbox_replies(&waiting_replies.read(cx).get().clone(), cx);
        // Bots' automations run while the app is open.
        Self::start_scheduler(cx);
        // The data is loaded, the bots have their keys and the app listens for their calls.
        this.app_started(cx);
        this.save_settings();
        if let Some(path) = to_add {
            cx.defer_in(window, move |_, window, cx| Self::repo_picked(path, Added::Open, window, cx));
        }
        this
    }

    /// Answers the agents' tool server: where a thread works, and showing files.
    fn listen(&mut self, cx: &mut Context<Self>) {
        let path = ipc::socket_path();
        let (sender, requests) = async_channel::unbounded();
        self.app_requests = Some(sender.clone());
        match ipc::listen(&path, sender) {
            Ok(listener) => self.app_socket = Some((path, listener)),
            Err(err) => tracing::warn!("The agents can't reach the app: {err:#}"),
        }
        cx.spawn(async move |this, cx| {
            while let Ok((envelope, answer)) = requests.recv().await {
                // A request with a bot's key is that bot's, in its own thread, whatever it says.
                let settled = this
                    .update(cx, |this, cx| this.settle_caller(envelope, cx))
                    .unwrap_or_else(|_| Err("Agent Hub is closing".into()));
                let request = match settled {
                    Ok(request) => request,
                    Err(message) => {
                        let _ = answer.send(ipc::Response::Refused { message }).await;
                        continue;
                    }
                };
                let response = if let ipc::Request::Activate { repo } = request {
                    Some(cx.update(|cx| Self::activate(&this, repo, cx)))
                } else if let ipc::Request::McpToken { server, rejected } = request {
                    // Refreshing a token waits on the network: not on this thread.
                    let id = cx.update(|cx| crate::mcp::id_of(&data::hub(cx), &server));
                    let answer = answer.clone();
                    cx.background_spawn(async move {
                        let response = match id
                            .map(|id| crate::mcp::bearer(&id, rejected.as_ref().map(|t| t.0.as_str())))
                        {
                            Some(crate::mcp::Bearer::Token(token)) => ipc::Response::Token { token: ipc::Token(token) },
                            Some(crate::mcp::Bearer::Failed(message)) => ipc::Response::Error { message },
                            Some(crate::mcp::Bearer::SignIn) | None => ipc::Response::NeedsSignIn,
                        };
                        let _ = answer.send(response).await;
                    })
                    .detach();
                    None
                } else {
                    this.update(cx, |this, cx| this.answer(request, &answer, cx))
                        .unwrap_or(Some(ipc::Response::Error { message: "Agent Hub is closing".into() }))
                };
                // A merge claimed is answered once the git connector has checked it.
                if let Some(response) = response {
                    let _ = answer.send(response).await;
                }
            }
        })
        .detach();
    }

    /// Settles who the request in `envelope` is from (see [`crate::bot_keys`]): with a bot's key it
    /// runs as that bot, in the bot's own thread, which is made ready for it; without one it's as
    /// the tool servers the app starts itself send it. What's refused says why.
    fn settle_caller(&mut self, envelope: ipc::Envelope, cx: &mut Context<Self>) -> Result<ipc::Request, String> {
        let resolved = crate::bot_keys::resolve(envelope, |id| {
            self.bots.iter().find(|bot| bot.id == id).map(|bot| bot.thread.clone())
        })?;
        if let Some(bot) = resolved.bot.and_then(|id| self.bots.iter().find(|bot| bot.id == id).cloned()) {
            // The rate limit of the bot's key: over it the call is refused, and the bot told once a minute.
            if let Err(over) = crate::bot_keys::check_call(&bot.id) {
                if over.tell_bot {
                    self.tell_limit(&bot.id, "Your scripts hit a limit", &over.message, cx);
                }
                return Err(over.message);
            }
            self.bot_runner(&bot, cx);
        }
        Ok(resolved.request)
    }

    /// Another launch of the app: brings the window to the front, opening `repo` in it.
    fn activate(this: &gpui::WeakEntity<Self>, repo: Option<PathBuf>, cx: &mut App) -> ipc::Response {
        cx.activate(true);
        let Some(window) = cx.windows().into_iter().next() else {
            return ipc::Response::Error { message: "Agent Hub has no window".into() };
        };
        let shown = window.update(cx, |_, window, cx| {
            window.activate_window();
            let Some(repo) = repo.filter(|repo| repo.is_dir()) else { return };
            let _ = this.update(cx, |_, cx| Self::repo_picked(repo, Added::Open, window, cx));
        });
        match shown {
            Ok(()) => ipc::Response::Done,
            Err(err) => ipc::Response::Error { message: format!("{err:#}") },
        }
    }

    /// What the app answers `request`, or none yet: a tool call that claimed
    /// a merge is answered through `answer` once the git connector checked it.
    fn answer(
        &mut self,
        request: ipc::Request,
        answer: &async_channel::Sender<ipc::Response>,
        cx: &mut Context<Self>,
    ) -> Option<ipc::Response> {
        if let ipc::Request::Task { thread, tool, arguments } = &request {
            // A bot's own settings, which may answer later: a picture is read in the background.
            if ar_tools::bot_settings::NAMES.contains(&tool.as_str()) {
                return self.bot_settings_tool(thread, tool, arguments, answer, cx);
            }
            let result = self.task_tool(thread, tool, arguments, cx);
            if let (Ok(checking), Some(claim)) = (&result, self.claimed.take()) {
                self.wait_for_merge_check(claim, checking.clone(), answer.clone(), cx);
                return None;
            }
            return Some(match result {
                Ok(text) => ipc::Response::Text { text },
                Err(message) => ipc::Response::Error { message },
            });
        }
        match request {
            ipc::Request::McpCall { thread, server, tool, arguments, from } => {
                return self.mcp_call(&thread, (server, tool, arguments), from.as_deref(), answer, cx);
            }
            ipc::Request::McpTools { thread } => return self.mcp_tools(&thread, answer, cx),
            _ => {}
        }
        Some(match request {
            ipc::Request::Workspace { thread } => match self.runners.get(&thread) {
                Some(runner) => {
                    ipc::Response::Workspace { folder: runner.read(cx).folder().read(cx).path().to_path_buf() }
                }
                None => ipc::Response::Error { message: "No such thread is running".into() },
            },
            ipc::Request::Plan { thread, steps } => match self.runners.get(&thread).cloned() {
                Some(runner) => {
                    runner.update(cx, |runner, cx| runner.set_plan(steps, cx));
                    ipc::Response::Done
                }
                None => ipc::Response::Error { message: "The thread isn't open in Agent Hub".into() },
            },
            ipc::Request::Reveal { thread, path, line } => {
                // Only where the user is looking at the chat, or a file of it: it takes them off no other page.
                let chat = self.chat_at_hand().filter(|chat| chat.read(cx).runner().read(cx).id() == thread).cloned();
                match chat {
                    Some(chat) => {
                        chat.update(cx, |chat, cx| chat.open_file(path, line, cx));
                        ipc::Response::Done
                    }
                    None => ipc::Response::Error {
                        message: format!(
                            "The user is elsewhere in Agent Hub, so {path} wasn't opened. Name it in your reply \
                             instead: it's a link there."
                        ),
                    },
                }
            }
            ipc::Request::Notify { thread, text, from } => {
                let Some(bot) = self.bot_of_thread(&thread).map(|bot| bot.id.clone()) else {
                    return Some(ipc::Response::Error { message: "Only a bot hears a notice".into() });
                };
                let name = ar_tools::keys::script_name(from.as_deref());
                let card = ar_agents::delivery::MessageCard {
                    title: ar_tools::keys::script_title(from.as_deref()),
                    text: text.clone(),
                    source: None,
                };
                let notice = ar_agents::delivery::BotNotice {
                    group: format!("script: {name}"),
                    origin: ar_agents::delivery::Origin::App,
                    card,
                    kind: ar_agents::delivery::NoticeKind::Message(text),
                };
                self.queue_bot_notice(&bot, notice, cx);
                ipc::Response::Text { text: "Noted: your bot hears it with its next notices.".into() }
            }
            ipc::Request::Activate { .. }
            | ipc::Request::Task { .. }
            | ipc::Request::McpToken { .. }
            | ipc::Request::McpCall { .. }
            | ipc::Request::McpTools { .. } => ipc::Response::Done,
        })
    }

    /// Answers a tool call that made merge claim `claim` once the git
    /// connector checked it (`follow_review_git`), or with `checking` (the
    /// agent hears the outcome in a message then) if that takes longer than
    /// the tool server waits.
    fn wait_for_merge_check(
        &mut self,
        claim: String,
        checking: String,
        answer: async_channel::Sender<ipc::Response>,
        cx: &mut Context<Self>,
    ) {
        self.merge_answers.push((claim.clone(), answer.clone()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MERGE_ANSWER_WAIT).await;
            let _ = this.update(cx, |this, _| {
                let waiting = this.merge_answers.iter().position(|(id, _)| *id == claim);
                if let Some(index) = waiting {
                    this.merge_answers.remove(index);
                    let _ = answer.try_send(ipc::Response::Text { text: checking });
                }
            });
        })
        .detach();
    }

    /// Starts each agent briefly to learn its models, model and effort.
    fn ask_models(&self, cx: &mut Context<Self>) {
        for agent in self.agents.clone() {
            self.ask_models_of(&agent, cx);
        }
    }

    /// Asks `agent` what it offers in the active repo: its readiness,
    /// models and capabilities. Its connector answers in the background, and
    /// the catalog follows the data; what it said last time shows meanwhile.
    pub(super) fn ask_models_of(&self, agent: &DetectedAgent, cx: &mut Context<Self>) {
        let repo = self.workspace.active().map_or_default(Path::to_path_buf);
        data::apply(Actor::App, CatalogAction::Ask { agent: agent.kind, repo, asked: Asked::Offer }, cx);
    }

    /// Asks the agents of `kinds` again what they offer, and how the limits of
    /// `provider`'s plan stand, after the sign-in to it changed.
    fn ask_again(&self, provider: Provider, kinds: &[AgentKind], cx: &mut Context<Self>) {
        for agent in self.agents.iter().filter(|agent| kinds.contains(&agent.kind)) {
            self.ask_models_of(agent, cx);
        }
        if let Some(book) = UsageBook::global(cx) {
            book.update(cx, |book, cx| book.refresh(provider, cx));
        }
    }

    /// Opens `repo`, with the thread last open in it, or a new one.
    pub(super) fn show_repo(&mut self, repo: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.select(repo);
        self.look_up_operator(repo, cx);
        if self.repo_settings.as_ref().is_some_and(|settings| settings.read(cx).repo() != repo) {
            self.repo_settings = None;
        }
        if !self.open.contains_key(repo) {
            // The thread open when the app last closed, or a new one.
            if let Some(id) = self.saved_thread(repo, cx) {
                self.place_thread(repo, &id, window, cx);
            }
            if !self.open.contains_key(repo) {
                self.place_new_thread(repo, window, cx);
            }
            self.restore_files(repo, cx);
        }
        self.save_settings();
        cx.notify();
    }

    /// Opens a new chat where the operator last picked for one (a repo's
    /// checkout or new worktree, or no repo), unless the open one hasn't
    /// started yet. With no pick, or one of a repo since removed, it has no
    /// repo until one is picked.
    pub(super) fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (repo, worktree) = match places::store().read(|state| state.last_pick.clone()) {
            Some(RepoPick::Repo { path, worktree }) if self.workspace.repos().contains(&path) => (path, worktree),
            _ => (self.workspace.no_repo().to_path_buf(), false),
        };
        self.new_thread(&repo, window, cx);
        if let Some(runner) = self.unsent_chat(&repo, cx).map(|chat| chat.read(cx).runner().clone()) {
            runner.update(cx, |runner, cx| {
                runner.in_worktree = worktree;
                cx.notify();
            });
        }
        if let Some(chat) = self.active_chat().cloned() {
            chat.update(cx, |chat, cx| chat.focus_input(window, cx));
        }
    }

    /// Remembers where the operator picked for a chat to work, for the next new chat.
    pub(super) fn note_pick(repo: &Path, worktree: bool) {
        let pick = if settings::is_no_repo(repo) {
            RepoPick::NoRepo
        } else {
            RepoPick::Repo { path: repo.to_path_buf(), worktree }
        };
        places::store().update(|state| state.last_pick = Some(pick));
    }

    /// Opens a new thread in `repo` in Conversations, unless the open one hasn't started yet.
    pub(super) fn new_thread(&mut self, repo: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_bots(cx);
        self.show_rail(Rail::Conversations, cx);
        if self.workspace.active() != Some(repo) {
            self.offer_repo_init(repo, window, cx);
        }
        self.place_new_thread(repo, window, cx);
    }

    /// The open chat of `repo`, while it's a new one: nothing sent, nor kept.
    pub(super) fn unsent_chat(&self, repo: &Path, cx: &App) -> Option<&Entity<ChatView>> {
        self.open_chat(repo).filter(|chat| {
            let runner = chat.read(cx).runner().read(cx);
            runner.meta(cx).is_none() && self.workspace.thread(repo, runner.id()).is_none()
        })
    }

    /// Moves the new chat being written to the repo `to`: what's written in
    /// it, its agent and model, and whether it's to work in a worktree come
    /// along. Nothing was sent, so its thread in the old repo goes.
    pub(super) fn move_new_chat(&mut self, to: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.workspace.active().map(Path::to_path_buf);
        let Some((from, chat)) = from.and_then(|from| Some((from.clone(), self.unsent_chat(&from, cx)?.clone())))
        else {
            self.new_thread(to, window, cx);
            return;
        };
        if from == to {
            return;
        }
        let draft = chat.update(cx, ChatView::take_draft);
        let (choice, in_worktree) = {
            let runner = chat.read(cx).runner().read(cx);
            (runner.choice(), runner.in_worktree)
        };
        // The new chat's draft is kept by repo: it moves from one to the other.
        for (repo, draft) in [(to.to_path_buf(), draft), (from.clone(), Draft::default())] {
            let action = ThreadAction::SaveDraft { repo, thread: None, draft };
            if let Err(err) = data::database().apply(&Actor::Operator, &action) {
                tracing::error!("Could not move the message being written: {err}");
            }
        }
        self.forget_new_chat(&from);
        // One open in `to` already gives way too, so the new one reads the draft.
        if self.unsent_chat(to, cx).is_some() {
            self.forget_new_chat(to);
        }
        self.new_thread(to, window, cx);
        if let Some(runner) = self.open_chat(to).map(|chat| chat.read(cx).runner().clone()) {
            runner.update(cx, |runner, cx| {
                if let (Some(kind), model, effort) = choice {
                    runner.choose(kind, model, effort);
                }
                runner.in_worktree = in_worktree;
                cx.notify();
            });
        }
    }

    /// Drops `repo`'s open chat, a new one not sent.
    fn forget_new_chat(&mut self, repo: &Path) {
        if let Some(id) = self.open.remove(repo) {
            self.chats.remove(&id);
            self.runners.remove(&id);
            self.subscriptions.remove(&id);
        }
    }

    /// Opens a new thread in `repo`, unless the open one hasn't started
    /// yet, where Conversations shows it (behind a bot, if one is shown).
    fn place_new_thread(&mut self, repo: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.repo_settings = None;
        self.workspace.select(repo);
        if let Some(chat) = self.open_chat(repo)
            && chat.read(cx).runner().read(cx).meta(cx).is_none()
        {
            cx.notify();
            return;
        }
        let id = new_thread_id(now_millis());
        self.add_runner(repo, ThreadInit::new(id.clone()), cx);
        self.add_chat(&id, window, cx);
        self.open.insert(repo.to_path_buf(), id);
        self.save_settings();
        cx.notify();
    }

    /// Opens the chat `step` places after the open one in the list (before, when negative).
    pub(super) fn step_thread(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.chat_order(cx);
        if order.is_empty() {
            return;
        }
        let open = self.workspace.active().and_then(|repo| Some((repo, self.open.get(repo)?)));
        let current = open
            .filter(|_| !self.bot_side())
            .and_then(|(repo, id)| order.iter().position(|(p, open)| p == repo && open == id));
        let len = order.len().cast_signed();
        let next = match current {
            Some(at) => (at.cast_signed() + step).rem_euclid(len),
            None if step > 0 => 0,
            None => len - 1,
        };
        let (repo, id) = order[next.cast_unsigned()].clone();
        self.open_thread(&repo, &id, window, cx);
    }

    /// Opens the chat at `index`, as the list shows them.
    fn open_nth_thread(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        crate::app_usage::ran(Command::NumberedChat, How::Shortcut);
        if let Some((repo, id)) = self.chat_order(cx).get(index).cloned() {
            self.open_thread(&repo, &id, window, cx);
        }
    }

    /// Marks thread `id` of `repo` done, archiving it. If it was open, the
    /// repo's most recent other thread opens, or a new one.
    pub(super) fn mark_done(&mut self, repo: &Path, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.bot_of_thread(id).is_some() {
            return;
        }
        if let Some(runner) = self.runners.get(id).cloned() {
            runner.update(cx, ThreadRunner::mark_done);
        } else {
            self.mark_meta_done(repo, id);
            let thread = ar_tasks::ThreadRef { repo: repo.to_path_buf(), id: id.to_owned() };
            self.follow_thread(&thread, &ThreadEvent::MarkedDone, cx);
        }
        self.replace_open_thread(repo, id, window, cx);
        cx.notify();
    }

    pub(super) fn can_delete_chat(&self, thread: &ar_tasks::ThreadRef) -> bool {
        self.workspace.thread(&thread.repo, &thread.id).is_some()
            && !self.bots.iter().chain(&self.deleted_bots).any(|bot| bot.thread == thread.id)
            && !self.tasks.tasks().links_thread(thread)
    }

    /// Stops the session before removing the chat and its files.
    pub(super) fn delete_chat(
        &mut self,
        thread: &ar_tasks::ThreadRef,
        worktree: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let ar_tasks::ThreadRef { repo, id } = thread;
        if !self.can_delete_chat(thread) {
            return Err("This chat is gone or linked to a bot or ticket.".into());
        }
        let hub = data::database();
        // A task can be linked after the menu or confirmation was opened.
        let linked =
            hub.read(|read| Ok(ar_tasks::data::load(read)?.links_thread(thread))).map_err(|e| e.to_string())?;
        if linked {
            return Err("This chat is linked to a ticket.".into());
        }
        let runner = self.runners.get(id).cloned();
        if let Some(runner) = &runner {
            runner.update(cx, ThreadRunner::stop_for_delete);
        }
        let delete = || {
            self.store.remove_chat_files(repo, id).map_err(|err| err.to_string())?;
            let action = ThreadAction::Delete { repo: repo.clone(), id: id.clone(), worktree };
            hub.apply(&Actor::Operator, &action).map_err(|err| err.to_string())
        };
        let applied = match delete() {
            Ok(applied) => applied,
            Err(err) => {
                if let Some(runner) = &runner {
                    self.save_thread(runner, cx);
                }
                return Err(format!("Couldn't delete the chat. {err}"));
            }
        };
        self.subscriptions.remove(id);
        self.chats.remove(id);
        self.runners.remove(id);
        self.threads_seq = self.threads_seq.max(applied.changes.seq);
        self.workspace.remove_thread(repo, id);
        self.close_thread(thread, window, cx);
        cx.notify();
        Ok(())
    }

    /// Opens another chat of its repo where `thread` is open, when that's the repo shown.
    pub(super) fn close_thread(&mut self, thread: &ar_tasks::ThreadRef, window: &mut Window, cx: &mut Context<Self>) {
        let ar_tasks::ThreadRef { repo, id } = thread;
        if self.workspace.active() == Some(repo) {
            self.replace_open_thread(repo, id, window, cx);
        } else if self.open.get(repo) == Some(id) {
            self.open.remove(repo);
        }
    }

    fn replace_open_thread(&mut self, repo: &Path, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.get(repo).map(String::as_str) == Some(id) {
            self.open.remove(repo);
            let user_chats = self.user_chats();
            let next = self
                .workspace
                .threads(repo)
                .iter()
                .find(|t| t.state != ThreadState::Done && t.id != id && user_chats.contains(&t.id, &t.participants))
                .map(|t| t.id.clone());
            match next {
                Some(next) => self.place_thread(repo, &next, window, cx),
                None => self.place_new_thread(repo, window, cx),
            }
        }
    }

    /// Opens the thread `id` of `repo`, the operator's, in Conversations, from where it was
    /// left; a bot's opens what a link to it does.
    pub(super) fn open_thread(&mut self, repo: &Path, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let thread = ar_tasks::ThreadRef { repo: repo.to_path_buf(), id: id.to_owned() };
        if self.threads_bot(&thread, cx).is_some() {
            self.open_linked_thread(&thread, window, cx);
            return;
        }
        self.leave_bots(cx);
        self.show_rail(Rail::Conversations, cx);
        if self.workspace.active() != Some(repo) {
            self.offer_repo_init(repo, window, cx);
        }
        self.place_thread(repo, id, window, cx);
    }

    /// Opens the thread `id` of `repo` where Conversations shows the
    /// operator's chat (behind a bot, if one is shown).
    fn place_thread(&mut self, repo: &Path, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.repo_settings = None;
        self.workspace.select(repo);
        if !self.chats.contains_key(id) {
            if self.load_runner(repo, id, cx).is_none() {
                return;
            }
            self.add_chat(id, window, cx);
        }
        self.open.insert(repo.to_path_buf(), id.to_owned());
        self.save_settings();
        cx.notify();
    }

    /// The runner of thread `id` of `repo`, loaded from where it was left if needed.
    pub(crate) fn load_runner(
        &mut self,
        repo: &Path,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ThreadRunner>> {
        if let Some(runner) = self.runners.get(id) {
            return Some(runner.clone());
        }
        let meta = self.workspace.thread(repo, id).cloned()?;
        // Its newest items; earlier ones come as the chat scrolls up to them.
        let started = std::time::Instant::now();
        // As far back as its first open question.
        let open = meta.open_questions.as_ref().map(|open| open.at);
        let (offset, items) = data::database()
            .read(|read| {
                let asked = match open {
                    Some(at) => thread_data::transcript_len(read, id)?.saturating_sub(at),
                    None => 0,
                };
                thread_data::transcript_tail(read, id, TRANSCRIPT_PAGE.max(asked))
            })
            .unwrap_or_else(|err| {
                tracing::error!("Could not read the thread {id}: {err}");
                (0, Vec::new())
            });
        tracing::info!(
            thread = %id,
            items = items.len(),
            of = offset + items.len(),
            ms = started.elapsed().as_secs_f64() * 1000.,
            "Opened the thread"
        );
        let init = ThreadInit { id: id.to_owned(), meta: Some(meta), items, offset, bot: None, planner: false };
        Some(self.add_runner(repo, init, cx))
    }

    /// Starts following a thread: its session, saving it, and its folder.
    pub(crate) fn add_runner(
        &mut self,
        repo: &Path,
        mut init: ThreadInit,
        cx: &mut Context<Self>,
    ) -> Entity<ThreadRunner> {
        // A bot's thread runs as the bot from the start, however it came to be loaded:
        // a message that waited for it may start its session right away.
        if init.bot.is_none() {
            let bot = self.bots.iter().find(|bot| bot.thread == init.id);
            init.bot = bot.map(|bot| BotLink { store: self.bot_store.clone(), id: bot.id.clone() });
        }
        // A ticket's planner only reads, likewise from that first session on.
        init.planner |= self.tasks.tasks().planner_threads().any(|thread| thread.id == init.id);
        // A chat with no repo works in a folder of its own, made as its first session starts.
        let own_folder = settings::is_no_repo(repo).then(|| settings::no_repo_folder(&init.id));
        let workspace = init.meta.as_ref().and_then(|meta| meta.workspace.clone()).filter(|folder| folder.is_dir());
        let folder = self.folder(workspace.as_deref().or(own_folder.as_deref()).unwrap_or(repo), cx);
        let agents = thread_agents(&self.agents, init.meta.as_ref().map(|meta| meta.agent));
        let app = SharedContext {
            agents,
            catalog: self.catalog.clone(),
            app_socket: self.app_socket.as_ref().map(|(path, _)| path.clone()),
            app_requests: self.app_requests.clone(),
            store: self.store.clone(),
            policies: self.policies.clone(),
            reviews: self.reviews.clone(),
        };
        let policy = self.policy.entry(repo.to_path_buf()).or_insert_with(|| self.policies.policy(repo)).clone();
        let cwd = repo.to_path_buf();
        let id = init.id.clone();
        let runner = cx.new(|cx| ThreadRunner::new(app, cwd, init, folder, policy, cx));
        let subscriptions = vec![
            cx.subscribe(&runner, |this, runner, _: &SaveThread, cx| this.save_thread(&runner, cx)),
            cx.subscribe(&runner, |this, runner, _: &PassOn, cx| this.pass_on(&runner, cx)),
            cx.subscribe(&runner, |this, runner, MoveWorkspace(folder): &MoveWorkspace, cx| {
                let (repo, id) = (runner.read(cx).cwd().to_path_buf(), runner.read(cx).id().to_owned());
                let folder = this.folder(folder.as_deref().unwrap_or(&repo), cx);
                runner.update(cx, |runner, cx| runner.set_folder(folder.clone(), cx));
                if let Some(chat) = this.chats.get(&id) {
                    chat.update(cx, |chat, cx| chat.set_folder(folder, cx));
                }
                this.save_thread(&runner, cx);
            }),
            // Its task follows it.
            cx.subscribe(&runner, |this, runner, event: &ThreadEvent, cx| this.thread_event(&runner, event, cx)),
            {
                let mut requests = HashMap::new();
                cx.subscribe(&runner, move |this, runner, ItemsChanged(first): &ItemsChanged, cx| {
                    this.thread_prompt(&runner, *first, &mut requests, cx);
                })
            },
            // The sidebar shows which threads are working.
            cx.observe(&runner, |_, _, cx| cx.notify()),
        ];
        self.subscriptions.insert(id.clone(), subscriptions);
        self.runners.insert(id, runner.clone());
        self.follow_task_party(&runner, cx);
        // Followed again from here: what its agent asked before the app started may still wait.
        runner.update(cx, |runner, cx| runner.follow_open_questions(cx));
        runner
    }

    /// Shows thread `id`, whose runner is there.
    pub(super) fn add_chat(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ChatView>> {
        let runner = self.runners.get(id)?.clone();
        let chat = cx.new(|cx| ChatView::new(runner, window, cx));
        let workspace = cx.weak_entity();
        let reviews = self.reviews.clone();
        chat.update(cx, |chat, cx| {
            chat.set_workspace(workspace);
            chat.follow_work(reviews, cx);
        });
        Self::open_from_chat(&chat, window, cx);
        // A bot's processes show in the column beside its thread, which comes and goes with them.
        if self.runners.get(id).is_some_and(|runner| runner.read(cx).bot.is_some()) {
            let processes = chat.read(cx).processes().read(cx).live().clone();
            cx.observe(&processes, |_, _, cx| cx.notify()).detach();
        }
        self.chats.insert(id.to_owned(), chat.clone());
        Some(chat)
    }

    /// Resumes the threads that have messages waiting for their agents from before the app stopped.
    fn resume_waiting(&mut self, cx: &mut Context<Self>) {
        let homes = self.bots.iter().map(|bot| self.bot_store.home(&bot.id));
        let repos = self.workspace.chat_repos().map(Path::to_path_buf).chain(homes).collect::<Vec<_>>();
        let hub = data::database();
        let enabled: Vec<AgentKind> = self.agents.iter().map(|agent| agent.kind).collect();
        for repo in repos {
            let waiting: Vec<String> = self
                .workspace
                .threads(&repo)
                .iter()
                .filter(|thread| {
                    waits_at_start(thread, &enabled, || {
                        hub.read(|read| thread_data::queue(read, &thread.id))
                            .is_ok_and(|queue| !queue.held && (!queue.items.is_empty() || queue.notices.is_some()))
                    })
                })
                .map(|thread| thread.id.clone())
                .collect();
            for id in waiting {
                self.load_runner(&repo, &id, cx);
            }
        }
        // A bot can have a persisted batch before its first turn creates a thread record.
        for bot in self.bots.clone() {
            if self.workspace.thread(&self.bot_store.home(&bot.id), &bot.thread).is_none()
                && self.bot_can_take(&bot)
                && hub
                    .read(|read| thread_data::queue(read, &bot.thread))
                    .is_ok_and(|queue| !queue.held && queue.notices.is_some())
            {
                self.bot_runner(&bot, cx);
            }
        }
    }

    /// Starts a few interrupted turns at a time. A limited agent waits while
    /// the other agents can still take work.
    fn resume_interrupted(&self, cx: &mut Context<Self>) {
        let homes = self.bots.iter().map(|bot| self.bot_store.home(&bot.id));
        let repos = self.workspace.chat_repos().map(Path::to_path_buf).chain(homes);
        let mut pending = VecDeque::new();
        for repo in repos {
            pending.extend(
                self.workspace
                    .threads(&repo)
                    .iter()
                    .filter(|thread| thread.resume_on_start)
                    .map(|thread| ar_tasks::ThreadRef { repo: repo.clone(), id: thread.id.clone() }),
            );
        }
        if pending.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            while !pending.is_empty() {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if this.update(cx, |this, cx| this.resume_batch(&mut pending, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn resume_batch(&mut self, pending: &mut VecDeque<ar_tasks::ThreadRef>, cx: &mut Context<Self>) {
        let mut started = 0;
        for _ in 0..pending.len() {
            let Some(thread) = pending.pop_front() else { break };
            let Some(meta) = self.workspace.thread(&thread.repo, &thread.id) else { continue };
            if !meta.resume_on_start {
                continue;
            }
            // Its own agent, or who takes over from it, whose limits then count.
            let is_bots = self.bots.iter().any(|bot| bot.thread == thread.id);
            let successor = if is_bots { agents::bots_successor } else { agents::successor };
            let agent = successor(meta.agent, &self.agents).unwrap_or(meta.agent);
            if !self.agents.iter().any(|known| known.kind == agent)
                || matches!(
                    self.catalog.read(cx).readiness.get(&agent),
                    Some(Readiness::SignedOut { .. } | Readiness::Unsupported { .. })
                )
                || !thread.repo.is_dir()
            {
                continue;
            }
            let limited = UsageBook::global(cx)
                .and_then(|book| {
                    // Its provider stays, whoever takes over.
                    let plan = meta.agent.plan(meta.model.as_deref())?;
                    book.read(cx).status(plan).map(|status| status.is_limited(crate::clock::now()))
                })
                .unwrap_or(false);
            if limited {
                pending.push_back(thread);
                continue;
            }
            let bot = self.bots.iter().find(|bot| bot.thread == thread.id).cloned();
            let runner = if let Some(bot) = bot {
                Some(self.bot_runner(&bot, cx))
            } else if self.workspace.has_chats(&thread.repo) {
                self.load_runner(&thread.repo, &thread.id, cx)
            } else {
                None
            };
            if let Some(runner) = runner {
                // A thread whose questions wait on the user's answers goes on once they're answered.
                if runner.update(cx, ThreadRunner::resume_after_restart) {
                    started += 1;
                }
                if started == 2 {
                    break;
                }
            }
        }
    }

    /// The model of the workspace `path`, made when first needed: a repo's
    /// is kept while it's open, any other only while something uses it.
    pub(super) fn folder(&mut self, path: &Path, cx: &mut Context<Self>) -> Entity<Folder> {
        let keep = self.workspace.repos().iter().any(|repo| repo == path);
        self.folders.folder(path, keep, cx)
    }

    /// Saves the thread's record through a thread action (made the first
    /// time), and what changed in its conversation.
    pub(super) fn save_thread(&mut self, runner: &Entity<ThreadRunner>, cx: &mut Context<Self>) {
        let Some(meta) = runner.read(cx).meta(cx) else { return };
        let repo = runner.read(cx).cwd().to_path_buf();
        runner.update(cx, |runner, _| runner.save_queue());
        let known = self.workspace.thread(&repo, &meta.id).is_some();
        self.apply_thread(&if known {
            ThreadAction::Save { repo: repo.clone(), meta: meta.clone() }
        } else {
            ThreadAction::Create { repo: repo.clone(), meta: meta.clone() }
        });
        self.workspace.save_thread(&repo, meta.clone());
        // A pause starts or ends with a save of its thread.
        self.sync_bot_pauses(cx);
        if let Err(err) = runner.update(cx, |runner, _| runner.save_conversation()) {
            tracing::error!("Could not save the thread: {err}");
        }
        cx.notify();
    }

    /// The bots or their automations changed: the views that show them draw again.
    fn bots_changed(&mut self, cx: &mut Context<Self>) {
        // What waited for a deleted bot goes to it once it's back.
        let waiting = self.waiting_replies.read(cx).get().clone();
        self.deliver_inbox_replies(&waiting, cx);
        if let Some(page) = self.app_settings.clone() {
            page.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Applies `action` to the threads now, so what follows sees it; the
    /// sidebar's live query follows.
    /// Gives each runner the name its thread has in the data layer: a rename
    /// made elsewhere reaches the thread's own copy, so its saves keep it.
    fn sync_runner_titles(&self, cx: &mut Context<Self>) {
        for (id, runner) in &self.runners {
            if let Some(meta) = self.workspace.all_threads().find(|meta| meta.id == *id) {
                runner.update(cx, |runner, _| runner.set_title(&meta.title, meta.title_source));
            }
        }
    }

    /// Names thread `id` of `repo` `title`, as `source` (a person, or an
    /// agent) through its thread action; the name as kept, cleaned up.
    pub(super) fn rename_thread(
        &mut self,
        repo: &Path,
        id: &str,
        title: &str,
        source: TitleSource,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let action = ThreadAction::Rename { id: id.to_owned(), title: title.to_owned(), source };
        let applied = data::database().apply(&Actor::App, &action).map_err(|err| err.to_string())?;
        self.threads_seq = self.threads_seq.max(applied.changes.seq);
        let stored = data::database().read(|read| read.get::<StoredThread>(id)).map_err(|err| err.to_string())?;
        let meta = stored.ok_or_else(|| format!("There's no chat {id}"))?.meta;
        if let Some(runner) = self.runners.get(id) {
            runner.update(cx, |runner, _| runner.set_title(&meta.title, meta.title_source));
        }
        let name = meta.title.clone();
        self.workspace.save_thread(repo, meta);
        cx.notify();
        Ok(name)
    }

    pub(super) fn apply_thread(&mut self, action: &ThreadAction) {
        match data::database().apply(&Actor::App, action) {
            Ok(applied) => self.threads_seq = self.threads_seq.max(applied.changes.seq),
            Err(err) => tracing::error!("Could not save the thread: {err}"),
        }
    }

    /// Asks for a folder to add as a repo, and opens it.
    pub(super) fn add_repo(window: &mut Window, cx: &mut Context<Self>) {
        Self::pick_repo(Added::Open, window, cx);
    }

    /// Asks for a folder to add as a repo, and moves the new chat to it.
    pub(super) fn add_repo_to_new_chat(window: &mut Window, cx: &mut Context<Self>) {
        Self::pick_repo(Added::NewChat, window, cx);
    }

    /// Asks for a folder to add as a repo, and shows it in Repos.
    pub(super) fn add_repo_to_repos(window: &mut Window, cx: &mut Context<Self>) {
        Self::pick_repo(Added::Repos, window, cx);
    }

    fn pick_repo(then: Added, window: &mut Window, cx: &mut Context<Self>) {
        // A test hook, as headless there's no folder chooser to answer: the folder `AR_TEST_ADD_REPO` is picked.
        #[cfg(debug_assertions)]
        if let Some(path) = std::env::var_os("AR_TEST_ADD_REPO") {
            Self::repo_picked(PathBuf::from(path), then, window, cx);
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |_, window, cx| Self::repo_picked(path, then, window, cx));
        })
        .detach();
    }

    /// Offers initialization for a saved folder while keeping its chats and settings accessible.
    fn offer_repo_init(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace.repos().iter().any(|repo| repo == path)
            || !path.is_dir()
            || self.folders.get(path).is_some_and(|folder| folder.read(cx).info.root.is_some())
        {
            return;
        }
        let path = path.to_path_buf();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(super::repo_init::Ready::Initialized) = super::repo_init::ensure_repo(path.clone(), cx).await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(folder) = this.folders.get(&path) {
                        folder.update(cx, Folder::refresh);
                    }
                });
            }
        })
        .detach();
    }

    /// Checks the picked folder before adding it, then opens it or moves the new chat there.
    fn repo_picked(path: PathBuf, then: Added, window: &mut Window, cx: &mut Context<Self>) {
        let path = ar_repo::canonical(&path).unwrap_or(path);
        cx.spawn_in(window, async move |this, cx| {
            if super::repo_init::ensure_repo(path.clone(), cx).await.is_some() {
                let _ = this.update_in(cx, |this, window, cx| this.open_added_repo(&path, then, window, cx));
            }
        })
        .detach();
    }

    fn open_added_repo(&mut self, path: &Path, then: Added, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(folder) = self.folders.get(path) {
            folder.update(cx, Folder::refresh);
        }
        let from = self.workspace.active().map(Path::to_path_buf);
        self.workspace.add_repo(path.to_path_buf());
        if then == Added::Repos {
            // Repos stays, on the repo; the chats stay where they were.
            if let Some(from) = from {
                self.workspace.select(&from);
            }
            self.save_settings();
            self.open_repo_graph(path, cx);
            return;
        }
        if let Some(from) = from.filter(|_| then == Added::NewChat) {
            // Back to where the chat is before it moves.
            self.workspace.select(&from);
            self.move_new_chat(path, window, cx);
            let worktree = self.unsent_chat(path, cx).is_some_and(|chat| chat.read(cx).runner().read(cx).in_worktree);
            Self::note_pick(path, worktree);
        } else {
            self.leave_bots(cx);
            self.show_rail(Rail::Conversations, cx);
            self.show_repo(path, window, cx);
        }
    }

    /// Takes `repo` off the list, ending its threads' sessions; its threads stay saved.
    pub(super) fn remove_repo(&mut self, repo: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.remove_repo(repo);
        self.open.remove(repo);
        // Filters on its tasks would find nothing.
        let path = repo.display().to_string();
        let edits = self.board.views_mut().flat_map(|view| view.edits.values_mut());
        for edits in edits.filter(|edits| edits.has("repo", &path)) {
            edits.toggle("repo", &path);
        }
        self.runners.retain(|_, runner| runner.read(cx).cwd() != repo);
        self.chats.retain(|id, _| self.runners.contains_key(id));
        self.subscriptions.retain(|id, _| self.runners.contains_key(id));
        self.repo_files.remove(repo);
        self.repo_history.remove(repo);
        self.repo_diffs.remove(repo);
        self.repo_settings_tabs.remove(repo);
        self.repo_graphs.remove(repo);
        self.repo_commits.remove(repo);
        self.repo_workings.remove(repo);
        self.sidebar.repo_tabs.remove(repo);
        self.sidebar.repo_views.remove(repo);
        // Release the cache's ownership; any other view using it keeps it alive.
        self.folders.release(repo);
        if let Some(active) = self.workspace.active().map(Path::to_path_buf) {
            self.show_repo(&active, window, cx);
            self.offer_repo_init(&active, window, cx);
        }
        self.save_settings();
        cx.notify();
    }

    /// Remembers the repos and the one open; the UI state is noted as it's drawn.
    pub(super) fn save_settings(&mut self) {
        let (repos, last) = (self.workspace.repos().to_vec(), self.workspace.active().map(Path::to_path_buf));
        self.settings.repos.clone_from(&repos);
        self.settings.last_repo.clone_from(&last);
        let unchanged = app_settings::store().read(|settings| settings.repos == repos && settings.last_repo == last);
        if unchanged {
            return;
        }
        let saved = app_settings::store().try_update(|settings| {
            settings.repos = repos;
            settings.last_repo = last;
        });
        if let Err(err) = saved {
            tracing::error!("Could not save the settings: {err}");
        }
    }

    pub(super) fn open_chat(&self, repo: &Path) -> Option<&Entity<ChatView>> {
        self.open.get(repo).and_then(|id| self.chats.get(id))
    }

    /// Opens the app's settings and their category sidebar.
    pub(super) fn open_app_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_app_settings(window, cx);
        // Signed in or out elsewhere since.
        super::subscriptions::global(cx).update(cx, super::subscriptions::Subscriptions::read_claude);
        self.sidebar.visible = true;
        self.show_rail(Rail::Settings, cx);
    }

    /// The keys of the voice input shortcut let go, for the chat on screen.
    fn voice_keys_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(chat) = self.visible_chat().cloned() {
            chat.update(cx, |chat, cx| chat.voice_release(VoiceSource::Key, window, cx));
        }
    }

    /// Opens the settings at the setting `id`, pointing at it.
    pub(super) fn open_setting(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_app_settings(window, cx);
        if let Some(page) = self.app_settings.clone() {
            page.update(cx, |page, cx| page.show_setting(id, window, cx));
        }
    }

    fn ensure_app_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app_settings.is_none() {
            let (detected, catalog) = (self.detected.clone(), self.catalog.clone());
            let page = cx.new(|cx| SettingsPage::new(detected, catalog, window, cx));
            self.app_settings_events = Some(cx.subscribe_in(&page, window, Self::settings_page_event));
            cx.observe(&page, |_, _, cx| cx.notify()).detach();
            self.app_settings = Some(page);
        }
    }

    /// The operator's profile in `repo`: their Git identity and GitHub
    /// avatar, asked of the profile connector; the people the workspace
    /// follows bring it.
    fn look_up_operator(&mut self, repo: &Path, cx: &mut Context<Self>) {
        if self.operator.as_ref().is_some_and(|(of, _)| of == repo) {
            return;
        }
        let known = cx.try_global::<crate::ui::avatar::People>().and_then(|people| people.operator_in(repo).cloned());
        self.operator = known.map(|profile| (repo.to_path_buf(), profile));
        crate::ui::avatar::ask_operator(repo, false, cx);
    }

    /// Does what the settings page asks: restores a bot, removes a repo, or
    /// forgets a repo's reviewed marks.
    fn settings_page_event(
        &mut self,
        _: &Entity<SettingsPage>,
        event: &PageEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PageEvent::RestoreBot(id) => self.restore_deleted_bot(id, cx),
            PageEvent::ClearReviewed(repo) => {
                // At once, so the settings page shows none left as it draws again.
                let clear = ar_tasks::reviews::ReviewAction::ClearMarks { repo: repo.clone() };
                if let Err(err) = data::hub(cx).apply(&Actor::Operator, &clear) {
                    tracing::error!("Could not forget the reviewed files of {}: {err}", repo.display());
                }
                if let Some(page) = self.app_settings.clone() {
                    page.update(cx, |_, cx| cx.notify());
                }
            }
        }
        cx.notify();
    }

    /// Follows the settings that change how the workspace works.
    fn settings_changed(&mut self, change: &Change, cx: &mut Context<Self>) {
        let Change::Setting(id) = change else { return };
        if id == "default_model" {
            // Threads not started, and tickets without a model, show the new one.
            for runner in self.runners.values() {
                runner.update(cx, ThreadRunner::follow_default);
            }
            cx.notify();
        }
        if !(id.starts_with("agent_defaults.") && id.rsplit('.').next() == Some("path")) {
            return;
        }
        // Another command for an agent, once the path stops changing (it changes as it's typed).
        self.detect_agents(Duration::from_millis(600), cx);
    }

    /// Detects the agents again after `delay`, and asks those that changed
    /// (another command or version) what they offer. New threads, and those
    /// not started, use them.
    fn detect_agents(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.detecting += 1;
        let generation = self.detecting;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            if this.update(cx, |this, _| this.detecting != generation).unwrap_or(true) {
                return;
            }
            let detected = cx
                .background_spawn(async move {
                    agents::with_settings_paths(ar_agents::detect(), &app_settings::store().settings())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.detecting != generation {
                    return;
                }
                let before = std::mem::replace(&mut this.detected, detected);
                this.agents = offered(&this.detected);
                if let Some(page) = &this.app_settings {
                    let detected = this.detected.clone();
                    page.update(cx, |page, cx| page.set_agents(detected, cx));
                }
                // Before they're asked, so their connectors answer as they are now.
                this.share_agents(cx);
                // Hub's Claude models are those the Claude Code there now has.
                let claude = |agents: &[DetectedAgent]| agents.iter().find(|a| a.kind == AgentKind::Claude).cloned();
                let claude_changed = claude(&before) != claude(&this.detected);
                for agent in this.agents.clone() {
                    if !before.contains(&agent) || (claude_changed && agent.kind == AgentKind::Hub) {
                        this.ask_models_of(&agent, cx);
                    }
                }
                this.route_waiting(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Hands the agents to what holds its own copy of them.
    fn share_agents(&self, cx: &mut Context<Self>) {
        self.catalog.update(cx, |catalog, cx| {
            catalog.set_installed(&self.agents);
            cx.notify();
        });
        if let Some(book) = UsageBook::global(cx) {
            let agents = self.agents.clone();
            book.update(cx, |book, cx| book.set_agents(agents, cx));
        }
        // Threads not started yet offer only these.
        for runner in self.runners.values() {
            let agents = self.agents.clone();
            runner.update(cx, |runner, cx| runner.set_agents_if_new(agents, cx));
        }
    }

    pub(super) fn enabled_agents(&self) -> &[DetectedAgent] {
        &self.agents
    }

    /// Whether agent `kind` is on this machine.
    pub(super) fn agent_installed(&self, kind: AgentKind) -> bool {
        self.detected.iter().any(|agent| agent.kind == kind)
    }

    /// Opens the settings of `repo` in place of its thread, or closes them.
    pub(super) fn toggle_settings(&mut self, repo: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.repo_settings.as_ref().is_some_and(|settings| settings.read(cx).repo() == repo);
        self.leave_bots(cx);
        self.show_rail(Rail::Conversations, cx);
        self.show_repo(repo, window, cx);
        self.offer_repo_init(repo, window, cx);
        // The settings of the agent the repo's thread works with.
        let kind = self.open_chat(repo).and_then(|chat| chat.read(cx).runner().read(cx).agent_kind());
        let agent = kind.and_then(|kind| self.agents.iter().find(|agent| agent.kind == kind)).or(self.agents.first());
        self.repo_settings = match (open, agent) {
            (false, Some(agent)) => {
                let (repo, agent) = (repo.to_path_buf(), agent.clone());
                Some(cx.new(|cx| RepoSettingsView::new(repo, Some(agent), cx)))
            }
            _ => None,
        };
        self.save_settings();
        cx.notify();
    }

    /// The settings to show: those of the open repo.
    fn shown_settings(&self, cx: &mut Context<Self>) -> Option<Entity<RepoSettingsView>> {
        let settings = self.repo_settings.clone()?;
        let repo = settings.read(cx).repo().to_path_buf();
        if self.workspace.active() != Some(repo.as_path()) {
            return None;
        }
        Some(settings)
    }

    pub(super) fn terminals_open(&self, cx: &App) -> bool {
        self.terminals.read(cx).is_open()
    }

    /// Shows the terminals or hides them: a new one opens where the user is
    /// (see [`Self::terminal_folder`]) when there's none.
    pub(super) fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.terminal_folder(cx);
        let terminals = self.terminals.clone();
        terminals.update(cx, |terminals, cx| terminals.toggle(&folder, window, cx));
    }

    /// Gives the keys to what's on screen: a page open over the section's own,
    /// the history's search, the chat's message box, the review, the board, or
    /// else the window's content, which takes the app's keys.
    pub(super) fn focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What had them may be gone from the screen, and not all of these take them.
        self.root_focus.focus(window, cx);
        if let Some(step) = self.page_on_top().cloned() {
            self.focus_page(&step, window, cx);
        } else if self.sidebar.history_open {
            self.focus_history(window, cx);
        } else if self.review_history_showing() {
            self.focus_review_history(window, cx);
        } else if let Some(chat) = self.visible_chat().cloned() {
            chat.update(cx, |chat, cx| chat.focus_input(window, cx));
        } else if let Some(review) = self.review_page().cloned() {
            review.update(cx, |review, cx| review.focus(window, cx));
        } else if self.tickets_shown() {
            self.focus_board(window, cx);
        } else if self.rail() == Rail::Inbox {
            self.focus_inbox(window, cx);
        }
    }

    /// Where a terminal opens: the folder (or worktree) of the thread on
    /// screen or under the page open, the repo open in Repos, else the open repo, else home.
    fn terminal_folder(&self, cx: &App) -> PathBuf {
        if let Some(chat) = self.chat_under_page() {
            return chat.read(cx).cwd().to_path_buf();
        }
        if self.rail() == Rail::Repos
            && let Some(page) = &self.sidebar.repo_page
        {
            return page.repo.clone();
        }
        self.workspace
            .active()
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    pub(super) fn active_chat(&self) -> Option<&Entity<ChatView>> {
        self.workspace.active().and_then(|repo| self.open_chat(repo))
    }
}

/// A test hook (debug builds): `AR_TEST_START=last` starts in the section the app was left in.
fn starts_at_last() -> bool {
    cfg!(debug_assertions) && std::env::var("AR_TEST_START").is_ok_and(|start| start == "last")
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare_history(cx);
        self.prepare_repos(cx);
        // A graph that comes on screen takes the keys from what showed before, so Ctrl+F searches it at
        // once, and so it does after the row clicked is gone.
        let graph = self.graph_on_screen();
        if graph.is_some() && (graph != self.graph_with_keys || window.focused(cx).is_none()) {
            self.root_focus.focus(window, cx);
        }
        self.graph_with_keys = graph;
        self.prepare_page(window, cx);
        self.prepare_reviews(window, cx);
        if let Some(chat) = self.visible_chat() {
            let from_inbox = self.on_entry();
            chat.update(cx, |chat, _| chat.from_inbox = from_inbox);
        }
        self.read_on_screen(cx);
        self.settle_selection(cx);
        self.note_places(cx);
        self.count_places(cx);
        let theme = cx.theme().clone();
        let app_settings = self.app_settings.clone();
        let section = self.rail();
        let tasks = self.tickets_shown();
        let repos = section == Rail::Repos;
        let documents = section == Rail::Documents;
        let reviews = section == Rail::Reviews;
        let projects = section == Rail::Tasks && self.tickets_page() != TicketsPage::All;
        let history = section == Rail::Conversations && self.sidebar.history_open;
        let bots = section == Rail::Conversations && !history && self.bot_side();
        let threads = section == Rail::Conversations && !history && !bots;
        let settings = if threads { self.shown_settings(cx) } else { None };
        let chat = if threads && settings.is_none() { self.active_chat().cloned() } else { None };
        let page = self.page_on_top().cloned();
        let header = match (&settings, &page) {
            (_, Some(page)) => {
                let actions = self.page_actions(page, window, cx);
                Some(self.render_path(actions, window, cx))
            }
            _ if section == Rail::Inbox => Some(self.render_path(Vec::new(), window, cx)),
            _ if section == Rail::Settings => Some(SettingsPage::render_header(cx)),
            _ if section == Rail::Tasks => Some(match self.tickets_page() {
                TicketsPage::All => self.render_tasks_header(cx),
                TicketsPage::Project => {
                    let actions = self.project_actions(cx);
                    self.render_path(actions, window, cx)
                }
                TicketsPage::Projects => self.render_projects_list_header(cx),
            }),
            _ if self.review_history_showing() => Some(history_header("Pull request history", cx)),
            _ if reviews => {
                let actions = self.review_page().cloned();
                let actions =
                    actions.map_or_default(|screen| screen.update(cx, |screen, cx| screen.header_actions(window, cx)));
                Some(self.render_path(actions, window, cx))
            }
            _ if repos => Some(self.render_repos_header(window, cx)),
            _ if documents => {
                let open = self.documents.read(cx).open(cx);
                let actions = open.and_then(|key| self.plan_decision_controls(key, window, cx)).into_iter().collect();
                Some(self.render_path(actions, window, cx))
            }
            _ if history => Some(Self::render_history_header(cx)),
            _ if bots => {
                let actions = self.bot_column_toggle(cx).into_iter().collect();
                Some(self.render_path(actions, window, cx))
            }
            (Some(settings), _) => Some(settings.read(cx).render_header(cx)),
            (None, _) => chat.clone().map(|chat| {
                let actions = chat.update(cx, ChatView::header_actions);
                self.render_path(actions, window, cx)
            }),
        };
        let leading = title_bar::leading(self.navigation_width(window, cx), cx)
            .when(self.sidebar_visible(), |bar| {
                bar.justify_between().pr_2().child(title_bar::brand(cx)).child(Self::sidebar_toggle(cx, true))
            })
            .when(!self.sidebar_visible(), |bar| bar.justify_center().px_0().child(Self::sidebar_toggle(cx, false)));
        let title_bar = TitleBar::new().child(leading).children(header);

        let main = match (settings, chat) {
            _ if page.is_some() => {
                page.as_ref().map_or_else(|| div().into_any_element(), |page| self.render_page(page, window, cx))
            }
            _ if section == Rail::Inbox => self.render_inbox_main(cx),
            _ if section == Rail::Settings => {
                div().flex_1().min_w_0().h_full().children(app_settings).into_any_element()
            }
            _ if section == Rail::Tasks && !projects => self.render_tasks_main(window, cx),
            _ if reviews => self.render_reviews_main(cx),
            _ if projects => self.render_projects_main(window, cx),
            _ if repos => self.render_repos_main(window, cx),
            _ if documents => self.documents.read(cx).render_main(cx),
            _ if history => self.render_history(cx),
            _ if bots => h_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .track_focus(&self.bot_focus)
                .child(self.render_bots_main(window, cx))
                .into_any_element(),
            (Some(settings), _) => div().flex_1().min_w_0().h_full().child(settings).into_any_element(),
            (None, Some(chat)) => div().flex_1().min_w_0().h_full().child(chat).into_any_element(),
            (None, None) => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .child(icon(IconName::FolderOpen, IconSize::Xl).text_color(theme.muted_foreground))
                .child(div().text_color(theme.muted_foreground).child("No repos"))
                .child(
                    Button::new("add-first-repo")
                        .icon(icon(IconName::Plus, IconSize::Sm))
                        .label("Add repo")
                        .primary()
                        .on_click(cx.listener(|_, _, window, cx| Self::add_repo(window, cx))),
                )
                .into_any_element(),
        };

        let new_task = self.render_new_task_overlay(cx);
        super::outcomes::raise(new_task.is_some(), cx);
        let sidebar = self.sidebar_visible();
        let content = v_flex()
            .size_full()
            .relative()
            // Where the keys rest when nothing shown takes them: a child nothing can click, so a click
            // on bare ground doesn't move them there, under the handlers of this element.
            .child(div().absolute().size_0().track_focus(&self.root_focus))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.run(Command::ToggleSidebar, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewThread, window, cx| {
                this.run(Command::NewChat, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusComposer, window, cx| {
                this.run(Command::FocusMessage, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &StopTurn, window, cx| {
                if this.page_on_top().is_some() || this.reviews_screen_focused(window, cx) || this.selecting_in_inbox()
                {
                    // The global Stop Turn binding matches Escape before the keys of a page or of the
                    // inbox's list, and before the way back below: the turn of a chat under the page
                    // isn't what's stopped.
                    if !this.stop_in_entry(window, cx) {
                        cx.propagate();
                    }
                } else if this.rail() == Rail::Repos {
                    // Back from the search of the graph, or from the file open to its repo's graph.
                    if !this.leave_graph_search(window, cx) {
                        this.back_to_graph(cx);
                    }
                } else if let Some(chat) = this.visible_chat().cloned() {
                    chat.update(cx, |chat, cx| {
                        if !chat.voice_cancel(cx) && !chat.close_find(window, cx) {
                            chat.stop_turn(cx);
                        }
                    });
                }
            }))
            // Voice input goes to the chat on screen: its keys held record, letting go transcribes.
            .on_action(cx.listener(|this, _: &VoiceInput, window, cx| {
                if let Some(chat) = this.visible_chat().cloned() {
                    chat.update(cx, |chat, cx| {
                        chat.focus_input(window, cx);
                        chat.voice_press(VoiceSource::Key, window, cx);
                    });
                }
            }))
            // Letting go of the keys: GPUI doesn't report a shortcut's own keys coming up,
            // so its modifiers changing count, and any other key coming up.
            .capture_key_up(cx.listener(|this, _: &gpui::KeyUpEvent, window, cx| {
                this.pages.escape_up();
                this.inbox.key_up();
                this.voice_keys_up(window, cx);
            }))
            .on_modifiers_changed(
                cx.listener(|this, _: &gpui::ModifiersChangedEvent, window, cx| this.voice_keys_up(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextThread, window, cx| {
                this.run(Command::NextChat, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousThread, window, cx| {
                this.run(Command::PreviousChat, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextReview, window, cx| {
                this.run(Command::NextPullRequest, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| {
                this.run(Command::Search, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenThread1, window, cx| this.open_nth_thread(0, window, cx)))
            .on_action(cx.listener(|this, _: &OpenThread2, window, cx| this.open_nth_thread(1, window, cx)))
            .on_action(cx.listener(|this, _: &OpenThread3, window, cx| this.open_nth_thread(2, window, cx)))
            .on_action(cx.listener(|this, _: &OpenThread4, window, cx| this.open_nth_thread(3, window, cx)))
            .on_action(cx.listener(|this, _: &OpenThread5, window, cx| this.open_nth_thread(4, window, cx)))
            .on_action(cx.listener(|this, _: &OpenThread6, window, cx| this.open_nth_thread(5, window, cx)))
            .on_action(cx.listener(|this, _: &OpenThread7, window, cx| this.open_nth_thread(6, window, cx)))
            .on_action(cx.listener(|this, _: &OpenThread8, window, cx| this.open_nth_thread(7, window, cx)))
            .on_action(cx.listener(|this, _: &OpenThread9, window, cx| this.open_nth_thread(8, window, cx)))
            .on_action(cx.listener(|this, _: &ShowShortcuts, window, cx| {
                this.run(Command::Shortcuts, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                this.run(Command::ToggleTerminal, dispatched(window), window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.run(Command::Settings, dispatched(window), window, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                // Delete asks to delete the selected bot.
                if bots
                    && this.page_on_top().is_none()
                    && event.keystroke.key == "delete"
                    && !event.keystroke.modifiers.modified()
                    && !event.is_held
                    && !window.has_focused_input(cx)
                    && !window.has_active_dialog(cx)
                {
                    if let Some(id) = this.selected_bot() {
                        cx.stop_propagation();
                        this.confirm_bot_delete(&id, window, cx);
                    }
                    return;
                }
                if event.is_held || window.has_active_dialog(cx) {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let modifiers = event.keystroke.modifiers;
                // Undo beside the outcome in the status bar, where no text takes it.
                if key == "z"
                    && modifiers == gpui::Modifiers::secondary_key(cx)
                    && !window.has_focused_input(cx)
                    && super::outcomes::undo(window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                let find_key = key == "f" && modifiers == (gpui::Modifiers { control: true, ..Default::default() });
                if find_key && history {
                    cx.stop_propagation();
                    this.focus_history(window, cx);
                    return;
                }
                if find_key && this.review_to_search(window, cx).is_some() {
                    cx.stop_propagation();
                    this.run(Command::FindInChanges, How::Shortcut, window, cx);
                    return;
                }
                let on_process = matches!(this.page_on_top(), Some(PageStep::Process { .. }));
                if find_key && (on_process || this.visible_chat().is_some()) {
                    cx.stop_propagation();
                    this.run(Command::FindInChat, How::Shortcut, window, cx);
                    return;
                }
                if find_key && !this.quick_open.read(cx).is_shown() && this.search_graph(window, cx) {
                    cx.stop_propagation();
                    return;
                }
                // Escape goes back from a page to the one it was opened from, once nothing in the page or
                // over it took it. It comes here whatever keys Stop Turn has.
                if key == "escape"
                    && !modifiers.modified()
                    // The message box of a chat open from the inbox has no other use for it.
                    && (!window.has_focused_input(cx) || this.entry_chat_with_keys(window).is_some())
                    && this.page_on_top().is_some()
                    && this.board.picker.is_none()
                    && !this.board.new_task.as_ref().is_some_and(|form| form.open)
                {
                    cx.stop_propagation();
                    if !this.close_find_on_page(window, cx) {
                        this.escape_back(window, cx);
                    }
                    return;
                }
                // From a file in Repos it goes back to the graph, also when Stop Turn has other keys.
                if key == "escape"
                    && !modifiers.modified()
                    && !window.has_focused_input(cx)
                    && this.rail() == Rail::Repos
                {
                    cx.stop_propagation();
                    this.back_to_graph(cx);
                    return;
                }
                // N makes a ticket from anywhere in Tickets, in the project whose page is open.
                if projects
                    && key == "n"
                    && !modifiers.modified()
                    && !window.has_focused_input(cx)
                    && matches!(this.page_on_top(), None | Some(PageStep::Ticket { .. }))
                {
                    cx.stop_propagation();
                    this.run(Command::NewTicket, How::Shortcut, window, cx);
                    return;
                }
                if !tasks
                    || !matches!(this.page_on_top(), None | Some(PageStep::Ticket { .. }))
                    || this.board.new_task.as_ref().is_some_and(|form| form.open)
                {
                    return;
                }
                if find_key || (key == "/" && !modifiers.modified() && !window.has_focused_input(cx)) {
                    cx.stop_propagation();
                    this.run(Command::SearchTickets, How::Shortcut, window, cx);
                } else if key == "f" && !modifiers.modified() && !window.has_focused_input(cx) {
                    cx.stop_propagation();
                    this.run(Command::FilterTickets, How::Shortcut, window, cx);
                } else if key == "n"
                    && !modifiers.modified()
                    && !window.has_focused_input(cx)
                    && this.board.showing != super::board::Showing::Deleted
                {
                    // Also when the board itself hasn't the focus, such as after its filter menu closed.
                    cx.stop_propagation();
                    this.run(Command::NewTicket, How::Shortcut, window, cx);
                }
            }))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(title_bar)
            .child(
                h_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_rail(cx))
                    .when(sidebar, |row| row.child(self.render_sidebar(window, cx)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(div().flex().flex_1().min_h_0().w_full().child(main))
                            .when(self.terminals.read(cx).is_open(), |column| column.child(self.terminals.clone())),
                    )
                    .when(sidebar, |row| row.child(Self::render_sidebar_handle(window, cx))),
            )
            .child(self.status_bar.clone())
            .children(new_task)
            .child(self.hover_cards.clone());
        div().relative().size_full().child(content).child(self.lightbox.clone()).child(self.quick_open.clone())
    }
}

/// Whether `thread` is loaded as the app starts, to go on with what waited
/// for its agent (`queued` says whether messages or notices wait for it):
/// paused ones too, to go on when their agent's usage limit resets, and those
/// that wait to try again. Its agent
/// must be on, or Agent Hub's own to take over.
fn waits_at_start(thread: &ThreadMeta, enabled: &[AgentKind], queued: impl FnOnce() -> bool) -> bool {
    // What its agent asked waits for an answer, whichever agent that was.
    if thread.open_questions.is_some() && !thread.resume_on_start && thread.state != ThreadState::Done {
        return true;
    }
    !thread.resume_on_start
        && !matches!(thread.state, ThreadState::Failed | ThreadState::Done)
        && (enabled.contains(&thread.agent) || enabled.contains(&AgentKind::Hub))
        && (thread.paused.is_some() || thread.retry.is_some() || queued())
}

/// The agents a thread on `kind` knows: the `offered` ones, and its own when
/// it isn't among them, at the end. A thread on an agent whose program is gone
/// stays on it, readable.
fn thread_agents(offered: &[DetectedAgent], kind: Option<AgentKind>) -> Vec<DetectedAgent> {
    let mut agents = offered.to_vec();
    if let Some(kind) = kind
        && !agents.iter().any(|agent| agent.kind == kind)
    {
        agents.push(DetectedAgent::missing(kind));
    }
    agents
}

/// The agents of `detected` the app can drive.
fn offered(detected: &[DetectedAgent]) -> Vec<DetectedAgent> {
    detected.iter().filter(|agent| agents::offered(agent)).cloned().collect()
}

/// The live queries of who the operator is and who makes commits.
type People = (Entity<Live<Vec<OperatorProfile>>>, Entity<Live<Vec<GitAuthor>>>);

/// Follows who the operator is in each repo and who makes commits, as
/// the profile connector resolves them: kept in [`crate::ui::avatar::People`]
/// for every view that shows them.
fn follow_people(cx: &mut Context<WorkspaceView>) -> People {
    let operators = Live::new(&[<OperatorProfile as ar_data::Entity>::KIND], ar_profiles::data::operators, cx);
    let authors = Live::new(&[<GitAuthor as ar_data::Entity>::KIND], ar_profiles::data::authors, cx);
    let take_operators = |this: &mut WorkspaceView, operators: &[OperatorProfile], cx: &mut Context<WorkspaceView>| {
        for known in operators {
            remember_operator(&known.repo, &known.profile, cx);
            if let Some((of, shown)) = &mut this.operator
                && *of == known.repo
            {
                shown.clone_from(&known.profile);
            } else if this.operator.is_none() && this.workspace.active() == Some(known.repo.as_path()) {
                this.operator = Some((known.repo.clone(), known.profile.clone()));
            }
        }
        cx.notify();
    };
    cx.observe(&operators, move |this, operators, cx| {
        let operators = operators.read(cx).get().clone();
        take_operators(this, &operators, cx);
    })
    .detach();
    cx.observe(&authors, |_, authors, cx| {
        remember_authors(&authors, cx);
        cx.refresh_windows();
    })
    .detach();
    // What was resolved before shows at once.
    for known in operators.read(cx).get().clone() {
        remember_operator(&known.repo, &known.profile, cx);
    }
    remember_authors(&authors, cx);
    (operators, authors)
}

/// Keeps who makes commits, for every view that shows them.
fn remember_authors(authors: &Entity<Live<Vec<GitAuthor>>>, cx: &mut App) {
    let known = authors.read(cx).get().clone();
    cx.default_global::<crate::ui::avatar::People>().set_authors(&known);
}

/// Keeps who the operator is in `repo`, for every view that shows them.
fn remember_operator(repo: &Path, profile: &Profile, cx: &mut App) {
    cx.default_global::<crate::ui::avatar::People>().set_operator(repo, profile.clone());
    cx.refresh_windows();
}

/// Asks who the operator is in each of `repos`, for the views that show them.
fn look_up_operators(repos: &[PathBuf], cx: &mut Context<WorkspaceView>) {
    for repo in repos {
        crate::ui::avatar::ask_operator(repo, false, cx);
    }
}

/// The shortcuts dialog.
pub(super) fn show_shortcuts(window: &mut Window, cx: &mut App) {
    use gpui_component::WindowExt as _;
    window.open_dialog(cx, |dialog, _, cx| {
        let theme = cx.theme();
        dialog.title("Shortcuts").width(px(420.)).overlay_closable(true).child(
            v_flex().gap_1().text(Text::Sm, cx).children(crate::ui::shortcuts(cx).into_iter().filter_map(
                |(_, what, keys)| {
                    let keys = keys?;
                    Some(
                        h_flex()
                            .py_1()
                            .justify_between()
                            .child(div().text_color(theme.foreground).child(what))
                            .child(app_settings::keys_element(&keys, cx)),
                    )
                },
            )),
        )
    });
}

/// Every thread, with the change log's position it was read at.
type ThreadsSnapshot = (i64, Vec<StoredThread>);

fn threads_snapshot(read: &ar_data::Reader<'_>) -> Result<ThreadsSnapshot, ar_data::Error> {
    Ok((read.revision(thread_data::KINDS)?, thread_data::all(read)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_store::threads::{Participants, Pause};

    fn paused(agent: AgentKind, pause: Pause) -> ThreadMeta {
        ThreadMeta {
            id: "t1".into(),
            agent,
            title: "Port the parser".into(),
            title_source: TitleSource::FirstLine,
            created: 0,
            updated: 0,
            moved: 0,
            finished_at: None,
            session_id: None,
            model: None,
            effort: None,
            workspace: None,
            session_folder: None,
            branch: None,
            state: ThreadState::Paused,
            plan: Vec::new(),
            checkpoint: None,
            resume_on_start: false,
            background: false,
            paused: Some(pause),
            retry: None,
            participants: Participants::default(),
            first_start: None,
            open_questions: None,
        }
    }

    #[test]
    fn a_usage_pause_is_taken_up_at_start_only_if_its_agent_is_on() {
        let nothing_queued = || false;
        let own = paused(AgentKind::Claude, Pause::limit(100, Some(1_000), false));
        assert!(!waits_at_start(&own, &[AgentKind::Codex], nothing_queued));
        assert!(waits_at_start(&own, &[AgentKind::Claude], nothing_queued));
        // Nor is a thread that's done.
        let done = ThreadMeta { state: ThreadState::Done, ..own.clone() };
        assert!(!waits_at_start(&done, &[AgentKind::Codex], nothing_queued));
        // One that waits to try again is taken up too; one that failed isn't.
        let retry = Some(ar_store::threads::Retry { attempt: 1, at: 100, why: ar_agents::PassingError::Unreachable });
        let waiting = ThreadMeta { state: ThreadState::Retrying, paused: None, retry, ..own.clone() };
        assert!(waits_at_start(&waiting, &[AgentKind::Claude], nothing_queued));
        let failed = ThreadMeta { state: ThreadState::Failed, retry: None, ..waiting };
        assert!(!waits_at_start(&failed, &[AgentKind::Claude], nothing_queued));
        // With Agent Hub's own agent on, it takes over, so the thread is taken up.
        assert!(waits_at_start(&own, &[AgentKind::Hub], nothing_queued));
    }

    #[test]
    fn a_thread_knows_its_agent_when_its_gone() {
        let agent = |kind| DetectedAgent { kind, path: PathBuf::from(kind.name()), version: None };
        let there = [agent(AgentKind::Claude)];
        assert_eq!(thread_agents(&there, Some(AgentKind::Claude)), there);
        assert_eq!(thread_agents(&there, None), there);
        let gone = thread_agents(&there, Some(AgentKind::Codex));
        assert_eq!(gone, [agent(AgentKind::Claude), DetectedAgent::missing(AgentKind::Codex)]);
    }
}
