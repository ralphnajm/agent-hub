//! Pull requests and their local state:
//! the pull requests (kept in step with the tasks by the workspace), the
//! versions of their files and which of those the operator marked reviewed,
//! and the comments being written on each before they're sent. The marks
//! and drafts live in the data layer (`ar_tasks::reviews`) and change
//! through review actions.
//!
//! The chats show a review as a card and its ticket shows it; it's read and
//! answered on its own screen (`ui::pull_request`). An answer, a comment on its
//! conversation, a reply in one of its threads or resolving one goes back to
//! the workspace as a [`PullRequestEvent`], which applies it to the tasks, from
//! where it reaches the agent. What the git connector read of each review's
//! work (`ar_tasks::pull_request_git`) is here too, for the views.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use gpui::{App, Context, Entity, EventEmitter};

use crate::clock::now;
use crate::data::{self, Live};
use ar_data::{Actor, Entity as _};
use ar_store::reviewed::{Mark, Marks, repo_key};
use ar_tasks::files;
use ar_tasks::hosted::github_edits::{self, Outgoing};
use ar_tasks::hosted::publish;
use ar_tasks::model::{LineComment, PullRequestFile, ReviewAnswer, ReviewReply, ReviewRequest, Verdict};
use ar_tasks::pull_request_checks::{self, Book};
use ar_tasks::pull_request_git::{self, PullRequestGit};
use ar_tasks::reviews::{ReviewAction, ReviewDraft, ReviewedMark};
use ar_tasks::work::{self, Act, Agent, ChatWork, Facts, Seen, TicketWork, Work};
use ar_tasks::{
    FileStore, Party, PullRequest, PullRequestId, PullRequestOn, PullRequestRef, Task, TaskId, Tasks, ThreadRef,
};

/// What the operator did on a review.
#[derive(Debug, Clone)]
pub enum PullRequestEvent {
    /// Sent their comments, with a verdict or without.
    Answer { id: PullRequestId, answer: ReviewAnswer },
    /// Said something in a thread, resolved it or opened it again.
    Comment { id: PullRequestId, thread: u64, text: Option<String>, resolve: Option<bool>, private: bool },
    /// Posted a single comment on a line, file or the conversation.
    Single { id: PullRequestId, comment: LineComment },
    /// Asked someone else to review it too.
    AddReviewer { id: PullRequestId, party: Party },
    /// Rewrote its title or summary.
    EditReview { id: PullRequestId, title: Option<String>, summary: Option<String> },
    /// Asked the agent that did the work for something: to fix, update or merge it. That's the one of `chat`, where
    /// it was asked from, when nothing says whose the work is.
    Ask { id: PullRequestId, act: Act, chat: Option<ThreadRef> },
    /// Asked the agent of `thread` for a pull request of its work, as `text` says.
    AskForOne { thread: ThreadRef, text: String },
    /// Lets the review through the merge gate at its head anyway.
    OverrideGate { id: PullRequestId },
    /// Rewrote one of the operator's posted comments, or (without text) deleted it.
    /// `private` is what the comment was as it was opened, which one that took its place may not be.
    EditComment {
        id: PullRequestId,
        comment: ar_tasks::pull_request_edit::CommentRef,
        text: Option<String>,
        private: bool,
    },
}

impl EventEmitter<PullRequestEvent> for PullRequests {}

/// What the operator wrote on a review and hasn't sent yet.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Draft {
    pub comments: Vec<LineComment>,
    /// The comment being edited at the end of the Overview.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub overall: String,
    /// Whether that one stays in Agent Hub, on a pull request from GitHub.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub overall_private: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<ReviewReply>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

impl Draft {
    pub fn written(&self) -> usize {
        self.comments.len() + self.replies.len()
    }

    /// The draft with only the comment on the whole.
    fn only_overall(&self) -> Self {
        Self { overall: self.overall.clone(), overall_private: self.overall_private, ..Self::default() }
    }
}

/// The current file compared with the last Viewed mark on this ticket (or
/// thread, for a review on none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewStatus {
    Unviewed,
    Viewed,
    Changed,
}

fn viewed_status<'a>(
    mut marks: impl DoubleEndedIterator<Item = &'a Mark>,
    blob: &str,
    applies: impl Fn(PullRequestRef) -> bool,
) -> ViewStatus {
    // A mark names its review as it was named then: by its id, or the task id it had.
    let latest = marks.rfind(|mark| mark.review.as_deref().and_then(|id| id.parse().ok()).is_some_and(&applies));
    match latest {
        Some(mark) if mark.reviewed && mark.blob == blob => ViewStatus::Viewed,
        Some(mark) if mark.reviewed => ViewStatus::Changed,
        _ => ViewStatus::Unviewed,
    }
}

/// Every review, and what the operator did with them.
pub struct PullRequests {
    reviews: BTreeMap<PullRequestId, PullRequest>,
    /// The reviews by the task ids they had when reviews were tasks.
    aliases: HashMap<TaskId, PullRequestId>,
    /// What shows of each review's ticket: its key on its host if it's hosted, else `AH-N`.
    ticket_keys: HashMap<TaskId, String>,
    /// Each review ticket's title and status, for the Overview's Ticket section.
    ticket_facts: HashMap<TaskId, (String, ar_tasks::model::Status)>,
    /// Each repo's marks, by its key ([`repo_key`]), as the data layer has them.
    marks: HashMap<String, Marks>,
    /// Operator drafts, loaded from the data layer and saved by review actions.
    drafts: HashMap<PullRequestId, Draft>,
    _marks: Entity<Live<Vec<ReviewedMark>>>,
    /// What the git connector read of each review's work, and which it's reading now.
    git: pull_request_git::Book,
    _git: Entity<Live<pull_request_git::Book>>,
    /// What waits to go out to GitHub, by review.
    outgoing: BTreeMap<PullRequestId, Outgoing>,
    _outgoing: Entity<Live<BTreeMap<PullRequestId, Outgoing>>>,
    /// What the checks connector read of each repo's checks, and how each ran.
    checks: Entity<Live<Book>>,
    /// The agent behind each open review.
    agents: BTreeMap<PullRequestId, Agent>,
    _agents: Entity<Live<BTreeMap<PullRequestId, Agent>>>,
    /// The repos whose pull requests can be made on GitHub, with their names there.
    on_github: Entity<Live<BTreeMap<PathBuf, String>>>,
}

impl PullRequests {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let marks = Live::new(&[ReviewedMark::KIND], data::all::<ReviewedMark>, cx);
        let drafts = data::hub(cx).read(ar_tasks::reviews::drafts).unwrap_or_else(|err| {
            tracing::error!("Couldn't read review drafts: {err}");
            Vec::new()
        });
        cx.observe(&marks, |this: &mut Self, marks, cx| {
            this.marks = by_repo(marks.read(cx).get());
            cx.notify();
        })
        .detach();
        let git = Live::new(pull_request_git::KINDS, pull_request_git::book, cx);
        cx.observe(&git, |this: &mut Self, git, cx| {
            this.git = git.read(cx).get().clone();
            cx.notify();
        })
        .detach();
        let outgoing = Live::new(github_edits::KINDS, github_edits::all_outgoing, cx);
        cx.observe(&outgoing, |this: &mut Self, outgoing, cx| {
            this.outgoing = outgoing.read(cx).get().clone();
            cx.notify();
        })
        .detach();
        let checks = Live::new(pull_request_checks::KINDS, pull_request_checks::book, cx);
        cx.observe(&checks, |_, _, cx| cx.notify()).detach();
        let agents = Live::new(work::KINDS, work::agents, cx);
        cx.observe(&agents, |this: &mut Self, agents, cx| {
            // Threads change all the time; what's behind a pull request seldom does.
            if this.agents != *agents.read(cx).get() {
                this.agents.clone_from(agents.read(cx).get());
                cx.notify();
            }
        })
        .detach();
        let on_github = Live::new(publish::REPO_KINDS, publish::repos, cx);
        cx.observe(&on_github, |_, _, cx| cx.notify()).detach();
        Self {
            checks,
            agents: agents.read(cx).get().clone(),
            _agents: agents,
            on_github,
            outgoing: outgoing.read(cx).get().clone(),
            _outgoing: outgoing,
            reviews: BTreeMap::new(),
            aliases: HashMap::new(),
            ticket_keys: HashMap::new(),
            ticket_facts: HashMap::new(),
            marks: by_repo(marks.read(cx).get()),
            drafts: by_review(&drafts),
            _marks: marks,
            git: git.read(cx).get().clone(),
            _git: git,
        }
    }

    /// The repos' checks and how each ran.
    pub fn checks<'a>(&self, cx: &'a App) -> &'a Book {
        self.checks.read(cx).get()
    }

    /// The thread whose agent did review `id`'s work.
    pub fn agent(&self, id: PullRequestId) -> Option<&Agent> {
        self.agents.get(&id)
    }

    /// What says where review `id` stands.
    pub fn seen(&self, id: PullRequestId, cx: &App) -> Option<Seen> {
        Some(Seen::of(Facts {
            review: self.get(id)?,
            git: self.git(id),
            checks: self.checks(cx),
            outgoing: &self.outgoing(id),
            unsent: self.pending(id),
            agent: self.agent(id),
        }))
    }

    /// Where review `id` stands and what's to be done about it.
    pub fn work(&self, id: PullRequestId, cx: &App) -> Option<Work> {
        Some(work::work(&self.seen(id, cx)?))
    }

    /// The review of a chat's work.
    pub fn of_chat(&self, chat: ChatWork<'_>) -> Option<PullRequestId> {
        work::pull_request_of(self.reviews.values(), chat, |id| self.agent(id).map(|agent| &agent.thread))
    }

    /// What the work of `ticket` is, whose agent is at the work `here`.
    pub fn of_ticket(
        &self,
        ticket: &Task,
        own: Option<PullRequestId>,
        here: Option<ChatWork<'_>>,
    ) -> Option<TicketWork> {
        work::of_ticket(ticket, own.and_then(|own| self.get(own)), here, self.reviews.values())
    }

    /// What of review `id` waits to go out to GitHub.
    pub fn outgoing(&self, id: PullRequestId) -> Outgoing {
        self.outgoing.get(&id).cloned().unwrap_or_default()
    }

    /// The repository on GitHub (`owner/name`) review `id` can be published to: none for one that's there or
    /// over, has no branch of its own, or is of a repo that doesn't sync with GitHub.
    pub fn publishes_to(&self, id: PullRequestId, cx: &App) -> Option<String> {
        let review = self.get(id).filter(|review| publish::publishable(review))?;
        self.on_github.read(cx).get().get(review.repo.as_ref()?).cloned()
    }

    /// What the git connector last read of review `id`'s work.
    pub fn git(&self, id: PullRequestId) -> Option<&PullRequestGit> {
        self.git.get(id)
    }

    /// Whether the git connector is reading (or pinning) review `id` now.
    pub fn is_updating(&self, id: PullRequestId) -> bool {
        self.git.is_updating(id)
    }

    /// Takes the reviews from `tasks` again, after they changed.
    pub fn sync(&mut self, tasks: &Tasks, cx: &mut Context<Self>) {
        self.reviews = tasks.reviews().map(|review| (review.id, review.clone())).collect();
        self.aliases = self
            .reviews
            .values()
            .flat_map(|review| review.request.aliases.iter().map(move |alias| (*alias, review.id)))
            .collect();
        self.ticket_keys = self
            .reviews
            .values()
            .filter_map(PullRequest::ticket)
            .map(|ticket| (ticket, tasks.key_of(ticket)))
            .collect();
        self.ticket_facts = self
            .reviews
            .values()
            .filter_map(PullRequest::ticket)
            .filter_map(|ticket| {
                let task = tasks.get_including_deleted(ticket)?;
                Some((ticket, (task.title.clone(), task.status)))
            })
            .collect();
        let closed: Vec<_> = self
            .drafts
            .iter()
            .filter(|(id, draft)| {
                let review = self.reviews.get(id);
                // What's in the comment box of the whole review stays while it takes comments.
                let commenting = review.is_some_and(|review| !review.closed_with_ticket())
                    && **draft == draft.only_overall()
                    && !draft.overall.is_empty();
                !review.is_some_and(PullRequest::is_open) && !commenting
            })
            .map(|(id, _)| *id)
            .collect();
        for id in closed {
            let draft = self.drafts.remove(&id).unwrap_or_default();
            // Their files go with them; the comment box of a review that's over still takes comments.
            let commented = self.reviews.get(&id).is_some_and(|review| !review.closed_with_ticket());
            let store = FileStore::app();
            let name = files::review_draft(id);
            let dropped = if commented && !draft.overall.is_empty() {
                let texts: Vec<&str> = draft.comments.iter().map(|c| c.text.as_str()).collect();
                let replies = draft.replies.iter().map(|reply| reply.text.as_str());
                let texts: Vec<&str> = texts.into_iter().chain(replies).collect();
                store.drop_embedded(&name, &texts.join("\n"), &[&draft.overall])
            } else {
                store.discard(&name)
            };
            if let Err(err) = dropped {
                tracing::warn!("Couldn't drop the files of the draft of pull request {id}: {err}");
            }
            if commented && !draft.overall.is_empty() {
                self.drafts.insert(id, draft.only_overall());
            }
            self.keep_draft(id, cx);
        }
        cx.notify();
    }

    /// What shows of ticket `id`, a review's: its key on its host if it's hosted, else `AH-N`.
    pub fn ticket_key(&self, id: TaskId) -> String {
        self.ticket_keys.get(&id).cloned().unwrap_or_else(|| id.to_string())
    }

    /// The title and status of ticket `id`, a review's, when it's known.
    pub fn ticket_facts(&self, id: TaskId) -> Option<&(String, ar_tasks::model::Status)> {
        self.ticket_facts.get(&id)
    }

    pub fn get(&self, id: PullRequestId) -> Option<&PullRequest> {
        self.reviews.get(&id)
    }

    /// The review `name` names: by its id, or a task id it had when reviews were tasks.
    pub fn named(&self, name: PullRequestRef) -> Option<&PullRequest> {
        match name {
            PullRequestRef::Id(id) => self.get(id),
            PullRequestRef::Task(id) => self.get(*self.aliases.get(&id)?),
        }
    }

    pub fn request(&self, id: PullRequestId) -> Option<&ReviewRequest> {
        Some(&self.get(id)?.request)
    }

    /// Viewed status on this ticket: a mark made on a version of the file
    /// stands for that version through the review's updates.
    pub fn viewed_status(&self, id: PullRequestId, path: &str, blob: Option<&str>) -> ViewStatus {
        let Some((review, blob)) = self.get(id).zip(blob) else { return ViewStatus::Unviewed };
        let Some(marks) = review.repo.as_ref().and_then(|repo| self.marks.get(&repo_key(repo))) else {
            return ViewStatus::Unviewed;
        };
        viewed_status(marks.history(path), blob, |marked| {
            self.named(marked).is_some_and(|marked| {
                marked.id == id || (review.on != PullRequestOn::Unlinked && marked.on == review.on)
            })
        })
    }

    /// The file versions recorded when this review was last requested.
    pub fn versions(&self, id: PullRequestId) -> &[PullRequestFile] {
        self.request(id).map_or(&[], ReviewRequest::changed_files)
    }

    /// The Viewed marks for the versions recorded in the request.
    pub fn progress(&self, id: PullRequestId) -> (usize, usize) {
        let files = self.versions(id);
        let viewed = files
            .iter()
            .filter(|file| self.viewed_status(id, &file.path, Some(&file.blob)) == ViewStatus::Viewed)
            .count();
        (viewed, files.len())
    }

    /// Marks the given version of `path` viewed in review `id`, or takes the mark back.
    pub fn set_reviewed(
        &mut self,
        id: PullRequestId,
        path: &str,
        blob: String,
        reviewed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.get(id).and_then(|review| review.repo.clone()) else { return };
        // Who: the operator as their repo's git config names them (the profile connector read it).
        let by = crate::ui::avatar::git_name(&repo, cx);
        let mark = Mark { path: path.to_owned(), blob, reviewed, by, at: now(), review: Some(id.key()) };
        // Shown at once; the live query brings the same mark back once it's committed.
        self.marks.entry(repo_key(&repo)).or_default().push(mark.clone());
        data::apply(Actor::Operator, ReviewAction::Mark { repo, mark }, cx);
        cx.notify();
    }

    /// The comments the operator wrote on open review `id` and hasn't sent,
    /// in the order written; a comment's index among them names it.
    pub fn written(&self, id: PullRequestId) -> &[LineComment] {
        self.drafts.get(&id).map_or(&[], |draft| draft.comments.as_slice())
    }

    /// The comment written on open review `id` as a whole, not sent yet.
    pub fn overall(&self, id: PullRequestId) -> &str {
        self.drafts.get(&id).map_or("", |draft| draft.overall.as_str())
    }

    /// Whether that comment stays in Agent Hub.
    pub fn overall_is_private(&self, id: PullRequestId) -> bool {
        self.drafts.get(&id).is_some_and(|draft| draft.overall_private)
    }

    pub fn set_overall_private(&mut self, id: PullRequestId, private: bool, cx: &mut Context<Self>) {
        self.drafts.entry(id).or_default().overall_private = private;
        self.keep_draft(id, cx);
        cx.notify();
    }

    /// Whether what waits to be sent on review `id` all stays in Agent Hub: then nothing of it, a verdict
    /// included, is for GitHub.
    pub fn only_private(&self, id: PullRequestId) -> bool {
        self.drafts.get(&id).is_some_and(|draft| {
            draft.written() > 0
                && draft.summary.trim().is_empty()
                && draft.comments.iter().all(|comment| comment.private)
                && draft.replies.iter().all(|reply| reply.private)
        })
    }

    /// How many comments and replies wait to be sent on review `id`.
    pub fn pending(&self, id: PullRequestId) -> usize {
        self.drafts.get(&id).map_or(0, Draft::written)
    }

    pub fn reviewing(&self, id: PullRequestId) -> bool {
        self.pending(id) > 0 || !self.summary(id).trim().is_empty()
    }

    pub fn add_comment(&mut self, id: PullRequestId, comment: LineComment, cx: &mut Context<Self>) {
        if comment.text.trim().is_empty() {
            return;
        }
        self.drafts.entry(id).or_default().comments.push(comment);
        self.keep_draft(id, cx);
        cx.notify();
    }

    /// Changes the text of the comment written `index`th, and whether it's private; an empty text removes it.
    pub fn edit_comment(&mut self, id: PullRequestId, index: usize, text: &str, private: bool, cx: &mut Context<Self>) {
        let Some(draft) = self.drafts.get_mut(&id) else { return };
        if text.trim().is_empty() {
            if index < draft.comments.len() {
                draft.comments.remove(index);
            }
        } else if let Some(comment) = draft.comments.get_mut(index) {
            text.trim().clone_into(&mut comment.text);
            comment.private = private;
        }
        self.keep_draft(id, cx);
        cx.notify();
    }

    /// Removes the comment written `index`th.
    pub fn remove_comment(&mut self, id: PullRequestId, index: usize, cx: &mut Context<Self>) {
        self.edit_comment(id, index, "", false, cx);
    }

    /// Keeps `text` as the comment on review `id` as a whole.
    pub fn set_overall(&mut self, id: PullRequestId, text: &str, cx: &mut Context<Self>) {
        let draft = self.drafts.entry(id).or_default();
        if draft.overall == text {
            return;
        }
        text.clone_into(&mut draft.overall);
        self.keep_draft(id, cx);
        cx.notify();
    }

    pub fn summary(&self, id: PullRequestId) -> &str {
        self.drafts.get(&id).map_or("", |draft| draft.summary.as_str())
    }

    pub fn replies(&self, id: PullRequestId) -> &[ReviewReply] {
        self.drafts.get(&id).map_or(&[], |draft| draft.replies.as_slice())
    }

    pub fn remove_reply(&mut self, id: PullRequestId, index: usize, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(&id)
            && index < draft.replies.len()
        {
            draft.replies.remove(index);
            self.keep_draft(id, cx);
            cx.notify();
        }
    }

    /// The texts written on review `id` and kept for later.
    pub fn texts(&self, id: PullRequestId) -> Vec<&str> {
        let Some(draft) = self.drafts.get(&id) else { return Vec::new() };
        let comments = draft.comments.iter().map(|comment| comment.text.as_str());
        let replies = draft.replies.iter().map(|reply| reply.text.as_str());
        comments.chain(replies).chain([draft.overall.as_str(), draft.summary.as_str()]).collect()
    }

    /// Saves drafts in the same order the operator edits and submits them.
    fn keep_draft(&self, id: PullRequestId, cx: &mut Context<Self>) {
        let draft = self.drafts.get(&id).filter(|draft| **draft != Draft::default());
        let draft = draft.and_then(|draft| serde_json::to_value(draft).ok());
        if let Err(err) = data::hub(cx).apply(&Actor::Operator, &ReviewAction::Draft { review: id, draft }) {
            tracing::error!("Couldn't save the draft of pull request {id}: {err}");
        }
    }

    /// Submits the round. The workspace forgets the draft after it commits.
    pub fn answer(&self, id: PullRequestId, verdict: Verdict, cx: &mut Context<Self>) {
        let draft = self.drafts.get(&id).cloned().unwrap_or_default();
        let comment = Some(draft.summary.trim().to_owned()).filter(|c| !c.is_empty());
        let answer = ReviewAnswer { verdict, comment, line_comments: draft.comments, replies: draft.replies };
        cx.emit(PullRequestEvent::Answer { id, answer });
    }

    /// Merges review `id` though the merge gate stops it: the gate is let through
    /// at its head (the timeline records it), then the answer is sent.
    pub fn answer_anyway(&self, id: PullRequestId, cx: &mut Context<Self>) {
        cx.emit(PullRequestEvent::OverrideGate { id });
        self.answer(id, Verdict::Merge, cx);
    }

    /// Asks the agent that did the work of review `id` for `act`, or that of the `chat` it's asked from.
    pub fn ask(id: PullRequestId, act: Act, chat: Option<ThreadRef>, cx: &mut Context<Self>) {
        cx.emit(PullRequestEvent::Ask { id, act, chat });
    }

    /// Asks the agent of `thread` for a pull request of its work, as `text` says.
    pub fn ask_for_one(thread: ThreadRef, text: String, cx: &mut Context<Self>) {
        cx.emit(PullRequestEvent::AskForOne { thread, text });
    }

    pub fn submitted(&mut self, id: PullRequestId, cx: &mut Context<Self>) {
        // The comment box of the whole review isn't part of an answer: its text stays.
        let left = self.drafts.remove(&id).unwrap_or_default().only_overall();
        if left != Draft::default() {
            self.drafts.insert(id, left);
            self.keep_draft(id, cx);
        }
        cx.notify();
    }

    pub fn post_single(id: PullRequestId, comment: LineComment, cx: &mut Context<Self>) {
        if !comment.text.trim().is_empty() {
            cx.emit(PullRequestEvent::Single { id, comment });
        }
    }

    /// Rewrites review `id`'s title or summary.
    pub fn edit_review(id: PullRequestId, title: Option<String>, summary: Option<String>, cx: &mut Context<Self>) {
        cx.emit(PullRequestEvent::EditReview { id, title, summary });
    }

    /// Rewrites `comment` of review `id` to `text`, or deletes it.
    pub fn rewrite_comment(
        id: PullRequestId,
        comment: ar_tasks::pull_request_edit::CommentRef,
        text: Option<String>,
        private: bool,
        cx: &mut Context<Self>,
    ) {
        cx.emit(PullRequestEvent::EditComment { id, comment, text, private });
    }

    /// Asks `party` to review `id` too.
    pub fn add_reviewer(id: PullRequestId, party: Party, cx: &mut Context<Self>) {
        cx.emit(PullRequestEvent::AddReviewer { id, party });
    }

    /// Says `text` (kept in Agent Hub if it's `private`) in thread `thread` of review `id`, and resolves it.
    pub fn reply(
        &mut self,
        id: PullRequestId,
        thread: u64,
        text: Option<String>,
        resolve: Option<bool>,
        private: bool,
        cx: &mut Context<Self>,
    ) {
        let text = text.map(|text| text.trim().to_owned()).filter(|text| !text.is_empty());
        if self.reviewing(id)
            && let Some(text) = text
        {
            self.drafts.entry(id).or_default().replies.push(ReviewReply {
                thread,
                text,
                resolve: resolve == Some(true),
                private,
            });
            self.keep_draft(id, cx);
            cx.notify();
        } else if text.is_some() || resolve.is_some() {
            cx.emit(PullRequestEvent::Comment { id, thread, text, resolve, private });
        }
    }
}

/// Every repo's marks, by its key, in the order they were made.
fn by_repo(marks: &[ReviewedMark]) -> HashMap<String, Marks> {
    let mut repos: HashMap<String, Vec<&ReviewedMark>> = HashMap::new();
    for mark in marks {
        repos.entry(mark.repo_key.clone()).or_default().push(mark);
    }
    repos
        .into_iter()
        .map(|(key, mut marks)| {
            marks.sort_by_key(|mark| mark.n);
            (key, marks.into_iter().map(|mark| mark.mark.clone()).collect())
        })
        .collect()
}

/// The drafts that read as drafts, by review.
fn by_review(drafts: &[ReviewDraft]) -> HashMap<PullRequestId, Draft> {
    drafts.iter().filter_map(|draft| Some((draft.review, serde_json::from_value(draft.draft.clone()).ok()?))).collect()
}

/// The id of the pull request a call opened, from what it answered: "Pull request PR-5 is open…",
/// or "Review CR-5 is open…" in conversations from before.
pub fn review_id(output: &str) -> Option<PullRequestRef> {
    let rest = output.strip_prefix("Pull request ").or_else(|| output.strip_prefix("Review "))?;
    rest.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewed_carries_over_by_blob_on_the_same_ticket_until_unmarked() {
        let path = "src/file.rs";
        let status = |marks: &Marks, blob| {
            viewed_status(marks.history(path), blob, |review| {
                // A mark from when reviews were tasks names the review by the task id it had.
                matches!(review, PullRequestRef::Id(PullRequestId(2)) | PullRequestRef::Task(TaskId(3)))
            })
        };
        let mark = |review: &str, blob: &str, reviewed| Mark {
            path: path.into(),
            blob: blob.into(),
            reviewed,
            by: None,
            at: 0,
            review: Some(review.to_owned()),
        };

        let mut marks = Marks::default();
        assert_eq!(status(&marks, "first"), ViewStatus::Unviewed);
        marks.push(mark("r2", "first", true));
        marks.push(mark("r5", "second", true));
        assert_eq!(status(&marks, "first"), ViewStatus::Viewed);
        assert_eq!(status(&marks, "second"), ViewStatus::Changed);
        marks.push(mark("t3", "second", true));
        assert_eq!(status(&marks, "second"), ViewStatus::Viewed);
        assert_eq!(status(&marks, "first"), ViewStatus::Changed);
        marks.push(mark("t3", "second", false));
        assert_eq!(status(&marks, "second"), ViewStatus::Unviewed);
        assert_eq!(status(&marks, "first"), ViewStatus::Unviewed);
    }

    fn comment(text: &str) -> LineComment {
        LineComment {
            path: "a.rs".into(),
            line: Some(3),
            end_line: Some(5),
            old_side: false,
            start_old_side: None,
            text: text.into(),
            code: None,
            from: None,
            private: false,
        }
    }

    #[test]
    fn pending_feedback_and_summary_are_kept_together() {
        use gpui::{AppContext as _, TestAppContext};
        use std::sync::Arc;

        let cx = TestAppContext::single();
        let hub = Arc::new(ar_data::Hub::in_memory().unwrap());
        let reviews = cx.update(|cx| {
            data::use_hub(hub.clone(), cx);
            cx.new(PullRequests::new)
        });
        let id = PullRequestId(1);
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = sent.clone();
        cx.update(|cx| {
            cx.subscribe(&reviews, move |_, event: &PullRequestEvent, _| {
                if let PullRequestEvent::Answer { answer, .. } = event {
                    heard.lock().unwrap().push(answer.clone());
                }
            })
            .detach();
        });

        reviews.update(&mut cx.clone(), |reviews, cx| {
            reviews.add_comment(id, comment("Handle the empty list"), cx);
            reviews.set_overall(id, "Add a test.", cx);
            reviews.reply(id, 3, Some("One more case.".into()), None, true, cx);
            reviews.set_overall_private(id, true, cx);
            assert!(!reviews.only_private(id));
            reviews.edit_comment(id, 0, "Handle the empty list", true, cx);
            assert!(reviews.only_private(id));
        });
        let stored = hub.read(ar_tasks::reviews::drafts).unwrap();
        let draft: Draft = serde_json::from_value(stored[0].draft.clone()).unwrap();
        assert_eq!(draft.written(), 2);
        assert_eq!(draft.overall, "Add a test.");
        assert!(draft.overall_private && draft.comments[0].private && draft.replies[0].private);

        reviews.update(&mut cx.clone(), |reviews, cx| reviews.answer(id, Verdict::Commented, cx));
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].verdict, Verdict::Commented);
        assert_eq!(sent[0].comment, None);
        assert_eq!(sent[0].line_comments.len(), 1);
        assert_eq!(sent[0].replies[0].thread, 3);
        assert!(sent[0].line_comments[0].private && sent[0].replies[0].private);
        // Draft deletion belongs to the commit that records the answer.
        assert_eq!(hub.read(ar_tasks::reviews::drafts).unwrap().len(), 1);
    }

    #[test]
    fn the_views_read_what_the_git_connector_stored() {
        use ar_repo::changes::ChangeKind;
        use ar_repo::files::FileChange;
        use ar_tasks::pull_request_git::{ChangedPath, PullRequestGitAction};
        use gpui::{AppContext as _, TestAppContext};
        use std::sync::Arc;

        let cx = TestAppContext::single();
        let hub = Arc::new(ar_data::Hub::in_memory().unwrap());
        let reviews = cx.update(|cx| {
            data::use_hub(hub.clone(), cx);
            cx.new(PullRequests::new)
        });
        let id = PullRequestId(2);
        let started = ar_repo::git::started_here();
        // Opening a review asks for a read: it shows as updating, and nothing waits on git.
        hub.apply(&Actor::App, &PullRequestGitAction::Ask { review: id }).unwrap();
        cx.run_until_parked();
        reviews.read_with(&cx, |reviews, _| {
            assert!(reviews.is_updating(id));
            assert!(reviews.git(id).is_none());
        });
        // The connector stores what it read; the views take it from there.
        let mut git = PullRequestGit::new(id, 1);
        let change = FileChange { path: "a.rs".into(), kind: ChangeKind::Modified, additions: 2, deletions: 1 };
        git.files = vec![ChangedPath { change, blob: "b".repeat(40) }];
        let connector = Actor::Connector { name: ar_store::git_data::CONNECTOR.into() };
        hub.apply(&connector, &PullRequestGitAction::Read { git: Box::new(git), asked_at: i64::MAX }).unwrap();
        cx.run_until_parked();
        reviews.read_with(&cx, |reviews, _| {
            assert!(!reviews.is_updating(id));
            let read = reviews.git(id).unwrap();
            assert_eq!(read.changes()[0].additions, 2);
            assert_eq!(read.versions()["a.rs"], "b".repeat(40));
        });
        assert_eq!(ar_repo::git::started_here(), started, "the views start no git");
    }

    #[test]
    fn drafts_from_before_threads_still_read() {
        // What was resolved of carried-over comments is the threads' to say now.
        let draft: Draft = serde_json::from_str(r#"{"comments":[],"resolved":[1]}"#).unwrap();
        assert_eq!(draft, Draft::default());
        assert!(!serde_json::to_string(&Draft::default()).unwrap().contains("overall"));
    }

    #[test]
    fn reads_the_review_a_call_opened() {
        assert_eq!(review_id("Review r13 is open for the operator."), Some(PullRequestRef::Id(PullRequestId(13))));
        assert_eq!(review_id("Review r13 is updated on t4."), Some(PullRequestRef::Id(PullRequestId(13))));
        // As reviews that were tasks said it: their task id still names them.
        assert_eq!(review_id("Review t13 is updated on t4."), Some(PullRequestRef::Task(TaskId(13))));
        for said in ["Pull request PR-13 is open for the operator.", "Review PR-13 is open for the operator."] {
            assert_eq!(review_id(said), Some(PullRequestRef::Id(PullRequestId(13))), "{said}");
        }
        assert_eq!(review_id("Something else"), None);
    }
}
