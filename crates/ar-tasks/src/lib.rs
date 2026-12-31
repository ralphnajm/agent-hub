//! Tasks: things to do for the operator, for bots, or for agents in threads,
//! tracked by status across threads (a kanban), with their history.
//!
//! A task is done by working on it in threads: one executing thread drives
//! it, others are attached for context. The per-thread plan (`set_plan`)
//! stays the checklist inside a thread; tasks are the unit across threads.
//!
//! - [`model`]: what a task is, and what a review shows.
//! - [`pull_request`]: a pull request, its own entity attached to a ticket or a thread.
//! - [`tasks`]: every change as an [`Op`](tasks::Op), keeping the status rules.
//! - [`permissions`]: who may do what.
//! - [`query`]: finding tasks, the board, what waits on the operator.
//! - [`history`]: what happened to a task.
//! - [`mentions`]: the parties a comment mentions, asking them to respond.
//! - [`replies`]: replies to a ticket's comments, one level deep.
//! - `asked`: whom the operator's reply goes to, as who asked them something.
//! - [`people`]: the people tasks are for and watched by.
//! - [`git_authors`]: who makes commits, by the address in them.
//! - [`code`]: whose code a pull request or folder has, and where it runs as an app.
//! - [`plan`]: a ticket's Plan, a document kept in versions and approved by its assignee.
//! - [`events`]: what happens to them, as the events bots' automations wait for.
//! - [`inbox`]: what's new for the operator, one entry a ticket or pull request.
//! - [`files`]: the files kept with tasks, and how their text embeds them.
//! - [`projects`]: groups of tickets with a lead, a status and dates.
//! - [`project_updates`]: a written update on a project with a health, the latest giving the project's.
//! - [`milestones`]: the steps of a project that its tickets belong to.
//! - [`labels`]: the labels tickets carry.
//! - [`estimates`]: the scale a ticket's estimate is chosen from.
//! - [`data`]: the tasks in the data layer, changed by [`TaskAction`]s.
//! - [`pull_request_threads`]: a review's comment threads through its updates.
//! - [`reviews`]: reviewed marks and review drafts in the data layer.
//! - [`legacy`]: the tasks folder from before the data layer, imported once.
//! - [`legacy_reviews`]: reviews as they were kept when they were tasks.
//! - [`hosted`]: what a host's connector pulled, stored as hosted tickets, comments and people.
//! - [`sync`]: keeping tasks and their threads in step.
//! - [`routing`]: the agent a task that names none starts with.
//! - [`routing_history`]: what ran on each task and how the work turned out.
//! - [`widgets`]: cards in agents' messages, bound to the tickets and reviews they name.
//! - [`work`]: where a piece of work stands and what to do next, for the work panel.

mod asked;
pub mod bot_posts;
pub mod code;
pub mod connection;
pub mod data;
pub mod documents;
pub mod estimates;
pub mod events;
pub mod files;
pub mod git_authors;
pub mod history;
pub mod hosted;
pub mod hosted_keys;
pub mod inbox;
pub mod keys;
pub mod labels;
pub mod legacy;
pub mod legacy_reviews;
pub mod mentions;
pub mod milestones;
pub mod model;
pub mod outside;
pub mod participants;
pub mod people;
pub mod permissions;
pub mod plan;
pub mod project_updates;
pub mod projects;
pub mod pull_request;
pub mod pull_request_checks;
pub mod pull_request_edit;
pub mod pull_request_git;
pub mod pull_request_threads;
pub mod query;
pub mod remote;
pub mod replies;
pub mod restored;
pub mod review_delivery;
pub mod reviews;
pub mod routing;
pub mod routing_history;
pub mod sync;
pub mod tasks;
pub mod trash;
pub mod widgets;
pub mod work;

#[cfg(test)]
mod data_tests;
#[cfg(test)]
mod plan_document_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod pull_request_tests;
#[cfg(test)]
mod stored_tests;
#[cfg(test)]
mod tests;

pub use bot_posts::{BotPost, BotPostAction, BotPostId, PostKind, RequestOver};
pub use connection::{Connection, ConnectionAction, LearnPlanning, LearnTriage, unmapped_planning, without_triage};
pub use data::TaskAction;
pub use estimates::{EstimateKind, EstimateScale};
pub use files::FileStore;
pub use git_authors::{GitAuthor, GithubAuthor};
pub use hosted::{HostedAction, Pulled};
pub use inbox::{Inbox, InboxAction, InboxEntry};
pub use labels::{CreateLabel, Label, LabelId};
pub use milestones::{MilestoneAction, MilestoneId, ProjectMilestone};
pub use model::{
    Actor, AgentSpec, Assignee, OPERATOR, Party, Priority, Ran, Status, Task, TaskFile, TaskId, ThreadRef,
};
pub use permissions::Role;
pub use project_updates::{Health, ProjectUpdate, ProjectUpdateAction, ProjectUpdateId};
pub use projects::{NewProject, Project, ProjectAction, ProjectEdit, ProjectId, ProjectStatus};
pub use pull_request::{
    NewPullRequest, PullRequest, PullRequestHost, PullRequestId, PullRequestOn, PullRequestRef, PullRequestStatus,
    Reviewer,
};
pub use query::{PullRequestInbox, WaitsFor, review_activity};
pub use remote::{Account, Host, Remote, RemoteId};
pub use tasks::{AgentChange, Applied, Edit, NewHost, NewTask, Op, Refused, Tasks};
