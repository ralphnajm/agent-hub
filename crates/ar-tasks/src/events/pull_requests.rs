//! What a change to a review says happened to it, found by comparing the review before and after: the one way that
//! works for what's done here and for what GitHub's pull brings, which writes the whole conversation again each time.

use std::collections::BTreeSet;

use ar_data::{Entity as _, Refused, Touched, Tx};
use ar_store::automation_events::{
    Event, REVIEW_ANSWERED, REVIEW_CLOSED, REVIEW_COMMENTED, REVIEW_EVENTS, REVIEW_MERGED, REVIEW_OPENED,
    REVIEW_UPDATED, REVIEW_WAITING, capitalised, one_line, quoted,
};
use ar_store::automation_pending::{awaited, raise};

use super::{Known, NEWS_FOR, party, review_keys, who};
use crate::PullRequestHost;
use crate::data::invalid;
use crate::mentions::plain;
use crate::model::{PullRequestChange, PullRequestState, Verdict};
use crate::pull_request::PullRequest;
use crate::remote::RemoteId;
use crate::sync::{marked_private_note, private_note, with_note};
use crate::{Actor, Party, Task, Tasks};

/// Raises the events of the reviews among `touched`, if any automation waits for one.
pub(super) fn observe(tx: &mut Tx<'_>, touched: &[Touched]) -> Result<(), Refused> {
    let mut touched = touched.iter().filter(|touched| touched.kind == PullRequest::KIND).peekable();
    if touched.peek().is_none() || !awaited(&tx.read(), REVIEW_EVENTS).map_err(invalid)? {
        return Ok(());
    }
    let people = crate::people::all(&tx.read()).map_err(invalid)?;
    let bots = ar_store::bots::all(&tx.read()).map_err(invalid)?;
    let mut happened = Vec::new();
    for touched in touched {
        // One that's gone, as its ticket was purged, is no news.
        let Some(after) = tx.read().get::<PullRequest>(&touched.id).map_err(invalid)? else { continue };
        let ticket = match after.ticket() {
            Some(ticket) => tx.read().get::<Task>(&ticket.key()).map_err(invalid)?,
            None => None,
        };
        // A deleted ticket's review isn't there to see.
        if after.host() == PullRequestHost::Local
            && after.ticket().is_some()
            && ticket.as_ref().is_none_or(|ticket| ticket.deleted)
        {
            continue;
        }
        let tasks = Tasks::new(ticket, 0);
        let known = Known { tasks: &tasks, people: &people, bots: &bots };
        happened.extend(known.review_events(touched.before().map_err(invalid)?.as_ref(), &after, tx.now()));
    }
    raise(tx, &happened, tx.now())
}

/// What an [`Item`] of a review is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum What<'a> {
    /// On its conversation.
    Comment,
    /// The comment at `index` of thread `thread`.
    Line { thread: u64, index: usize },
    /// An answer; its text is the comment on the whole.
    Round(&'a Verdict),
    /// Its author changed the work and asked again.
    Update,
    /// Someone was asked to review it too.
    Added(&'a Party),
}

impl What<'_> {
    fn same_kind(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Line { .. }, Self::Line { .. }) => true,
            (one, other) => one == other,
        }
    }

    /// Whether they're in the same place too. Not the index: a pull puts what isn't sent yet last.
    fn same_place(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Line { thread, .. }, Self::Line { thread: other, .. }) => thread == other,
            (one, other) => one == other,
        }
    }
}

/// Something someone said or did on a review.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Item<'a> {
    pub(crate) what: What<'a>,
    pub(crate) at: i64,
    pub(crate) by: &'a Actor,
    pub(crate) text: &'a str,
    /// Its id on the review's host, once it's there.
    pub(crate) remote: Option<&'a str>,
    /// Whether it stays in Agent Hub, of a review that's on a host.
    pub(crate) private: bool,
    /// Where it is in the timeline; none for a comment in a thread.
    pub(crate) event: Option<usize>,
}

fn items(review: &PullRequest) -> Vec<Item<'_>> {
    fn id(remote: Option<&RemoteId>) -> Option<&str> {
        remote.and_then(|remote| remote.id.as_deref())
    }
    let timeline = review.request.timeline.iter().enumerate().filter_map(|(n, event)| {
        let (what, text, remote) = match &event.what {
            PullRequestChange::Comment { text, remote, .. } => (What::Comment, text.as_str(), id(remote.as_ref())),
            PullRequestChange::Submitted { verdict, comment, remote, .. } => {
                (What::Round(verdict), comment.as_deref().unwrap_or_default(), id(remote.as_ref()))
            }
            PullRequestChange::Updated { .. } => (What::Update, "", None),
            PullRequestChange::ReviewerAdded { party, note } => {
                (What::Added(party), note.as_deref().unwrap_or_default(), None)
            }
            _ => return None,
        };
        Some(Item { what, at: event.at, by: &event.by, text, remote, private: event.is_private(), event: Some(n) })
    });
    let threads = review.request.threads.iter().flat_map(|thread| {
        thread.comments.iter().enumerate().map(|(index, said)| Item {
            what: What::Line { thread: thread.id, index },
            at: said.at,
            by: &said.by,
            text: &said.text,
            remote: id(said.remote.as_ref()),
            private: said.private,
            event: None,
        })
    });
    timeline.chain(threads).collect()
}

/// The items of `after` that `before` didn't have. One on the host is known by its id there. One that's only here
/// is by who said it when, as its text can be edited; and one new from the host is known when the same was only
/// here and now isn't: it was sent, and comes back as the operator's whoever wrote it.
pub(crate) fn new_items<'a>(before: Option<&'a PullRequest>, after: &'a PullRequest) -> Vec<Item<'a>> {
    let before = before.map_or_default(items);
    let on_host: BTreeSet<&str> = before.iter().filter_map(|item| item.remote).collect();
    let mut only_here: Vec<Item<'_>> = before.iter().filter(|item| item.remote.is_none()).copied().collect();
    let mut new = items(after);
    new.retain(|item| item.remote.is_none_or(|id| !on_host.contains(id)));
    let mut known = |same: &dyn Fn(&Item<'_>, &Item<'_>) -> bool| {
        new.retain(|item| match only_here.iter().position(|old| same(old, item)) {
            Some(at) => {
                only_here.remove(at);
                false
            }
            None => true,
        });
    };
    let stayed = |old: &Item<'_>, item: &Item<'_>| {
        item.remote.is_none() && old.what.same_place(&item.what) && (old.at, old.by) == (item.at, item.by)
    };
    // Those with the same text first, so that of two said in one second, the one that was sent is the one missing.
    known(&|old, item| stayed(old, item) && old.text == item.text);
    known(&|old, item| stayed(old, item));
    known(&|old, item| {
        item.remote.is_some()
            && old.what.same_kind(&item.what)
            && old.text.split_whitespace().eq(item.text.split_whitespace())
    });
    new
}

impl Known<'_> {
    /// An event about `review`, done by `actor`.
    fn review(&self, name: &str, at: i64, actor: Option<&Actor>, review: &PullRequest) -> Event {
        let on = self.event(name, at, actor, review.ticket().and_then(|ticket| self.tasks.get(ticket)));
        Event {
            item: format!("pull_request:{}", review.id),
            repo: review.repo.clone().or_else(|| on.repo.clone()),
            review: Some(review.key()),
            review_keys: review_keys(review),
            author: Some(who(&review.created_by)),
            reviewers: review.reviewers.iter().map(|reviewer| party(&reviewer.party)).collect(),
            host: Some(review.host().remote().map_or_else(|| "local".into(), |host| host.key().into())),
            title: Some(review.title.clone()),
            url: review.remote.as_ref().and_then(|remote| remote.url.clone()),
            ..on
        }
    }

    /// What happened to a review from `before` (none: it's new here) to `after`, oldest first, as of `now`.
    pub(super) fn review_events(&self, before: Option<&PullRequest>, after: &PullRequest, now: i64) -> Vec<Event> {
        let new = new_items(before, after);
        let mut events = self.standing(before, after);
        events.extend(self.said(after, &new, before.is_none_or(|before| before.request.merged.is_none())));
        events.retain(|event| event.at > now - NEWS_FOR);
        events.sort_by_key(|event| event.at);
        // That it waits on someone is so now, however old what led to it.
        events.extend(self.waiting(before, after, &new, now));
        events
    }

    /// Whether it was opened, got new commits on its host, was merged or closed.
    fn standing(&self, before: Option<&PullRequest>, after: &PullRequest) -> Vec<Event> {
        let of = review_named(after);
        let host = after.host().remote().map(|host| Actor::Host { host });
        let event =
            |name: &str, at: i64, by: Option<&Actor>, text: String| Event { text, ..self.review(name, at, by, after) };
        let mut events = Vec::new();
        // A local review whose branch gets a pull request is opened there.
        let was_there =
            before.filter(|before| before.host() == PullRequestHost::Github || after.host() == PullRequestHost::Local);
        match was_there {
            None => {
                let by = &after.created_by;
                let text = format!("{} opened {of}.", capitalised(&self.name(by)));
                events.push(event(REVIEW_OPENED, after.created, Some(by), text));
            }
            Some(before) if host.is_some() && !before.is_open() && after.is_open() => {
                events.push(event(REVIEW_OPENED, after.updated, host.as_ref(), format!("{of} was reopened.")));
            }
            Some(_) => {}
        }
        let head = |review: &PullRequest| review.request.snapshot.as_ref().map(|snapshot| snapshot.head.clone());
        // GitHub says neither who pushed nor whether it was only a rebase.
        if let Some(before) = was_there.filter(|_| host.is_some() && after.is_open())
            && let (Some(old), Some(new)) = (head(before), head(after))
            && old != new
        {
            events.push(event(REVIEW_UPDATED, after.updated, host.as_ref(), format!("{of} has new commits.")));
        }
        let last =
            |is: fn(&PullRequestChange) -> bool| after.request.timeline.iter().rev().find(|event| is(&event.what));
        if let Some(merged) = &after.request.merged
            && before.is_none_or(|before| before.request.merged.is_none())
        {
            let by =
                last(|what| matches!(what, PullRequestChange::Merged { .. })).map(|event| &event.by).or(host.as_ref());
            let text = match by {
                // Found on the base branch.
                None | Some(Actor::App | Actor::Host { .. }) => format!("{of} was merged."),
                Some(by) => format!("{} merged {of}.", capitalised(&self.name(by))),
            };
            events.push(event(REVIEW_MERGED, merged.at, by, text));
        }
        let ended = |review: &PullRequest| review.state() == PullRequestState::Closed;
        if ended(after) && before.is_some_and(|before| !ended(before)) {
            let by = last(|what| {
                matches!(
                    what,
                    PullRequestChange::Cancelled | PullRequestChange::Submitted { verdict: Verdict::Closed, .. }
                )
            });
            let text = match by {
                Some(by) => format!("{} closed {of} without merging it.", capitalised(&self.name(&by.by))),
                None => format!("{of} was closed without being merged."),
            };
            let at = by.map_or(after.updated, |by| by.at);
            events.push(event(REVIEW_CLOSED, at, by.map(|by| &by.by).or(host.as_ref()), text));
        }
        events
    }

    /// The updates, answers and comments among `new`, the new items of `review`; `unmerged` when it wasn't merged
    /// before. Each comment is told once: those of an answer with it.
    fn said(&self, review: &PullRequest, new: &[Item<'_>], unmerged: bool) -> Vec<Event> {
        let of = review_named(review);
        let place = |thread: u64| {
            review.request.thread(thread).map_or_else(|| "the review".into(), |thread| one_line(&thread.place(), 200))
        };
        let host = review.host().remote();
        let event = |name: &str, item: &Item<'_>, text: String, comment: &str| Event {
            text: with_note(text, host.filter(|_| item.private).map(private_note), " "),
            private: item.private,
            comment: Some(plain(comment.trim())).filter(|comment| !comment.is_empty()),
            ..self.review(name, item.at, Some(item.by), review)
        };
        let mut events = Vec::new();
        let mut with_answers = BTreeSet::new();
        for item in new {
            let by = capitalised(&self.name(item.by));
            match item.what {
                What::Update => {
                    // What its author said of it is the comment right after.
                    let said = new.iter().find(|said| {
                        said.what == What::Comment
                            && said.event == item.event.map(|n| n + 1)
                            && (said.at, said.by) == (item.at, item.by)
                    });
                    let said = said.map_or("", |said| said.text);
                    events.push(event(REVIEW_UPDATED, item, format!("{by} updated {of}."), said));
                }
                What::Round(verdict) => {
                    let round = item.event.map_or_default(|n| in_round(&review.request.timeline[n].what));
                    let mut said = vec![item.text.trim().to_owned()];
                    let mut lines = 0;
                    // In a round that went to its host, each that stayed is marked.
                    let mut some_private = false;
                    for line in new {
                        if let What::Line { thread, index } = line.what
                            && round.contains(&(thread, index))
                        {
                            with_answers.insert((thread, index));
                            let mark = if line.private && !item.private { " (private)" } else { "" };
                            some_private |= !mark.is_empty();
                            said.push(format!("On {}{mark}: {}", place(thread), line.text.trim()));
                            lines += 1;
                        }
                    }
                    said.retain(|said| !said.is_empty());
                    let said = said.join("\n\n");
                    // A comment sent on its own comes back from GitHub in a round that says nothing new.
                    if *verdict == Verdict::Commented && item.text.is_empty() && lines == 0 {
                        continue;
                    }
                    let told = |event: Event| Event {
                        text: with_note(event.text, host.filter(|_| some_private).map(marked_private_note), " "),
                        private: event.private || some_private,
                        ..event
                    };
                    // Merging it without an answer notes one: it's the merge.
                    if !(*verdict == Verdict::Merge && unmerged && review.request.merged.is_some()) {
                        events.push(told(Event {
                            to: Some(super::verdict(verdict).into()),
                            ..event(REVIEW_ANSWERED, item, answered(&by, verdict, &of), &said)
                        }));
                    }
                    if !said.is_empty() {
                        events.push(told(event(REVIEW_COMMENTED, item, format!("{by} commented on {of}."), &said)));
                    }
                }
                _ => {}
            }
        }
        for item in new.iter().filter(|item| !item.text.trim().is_empty()) {
            let by = capitalised(&self.name(item.by));
            let text = match item.what {
                // Agent Hub's own word on it, as that it's gone from GitHub.
                What::Comment if item.remote.is_none() && matches!(item.by, Actor::Host { .. }) => continue,
                What::Comment => format!("{by} commented on {of}."),
                What::Line { thread, index } if !with_answers.contains(&(thread, index)) => {
                    let did = if index == 0 { "commented" } else { "replied" };
                    format!("{by} {did} on {} in {of}.", place(thread))
                }
                _ => continue,
            };
            events.push(event(REVIEW_COMMENTED, item, text, item.text));
        }
        events
    }

    /// One for each it started waiting on.
    fn waiting(&self, before: Option<&PullRequest>, after: &PullRequest, new: &[Item<'_>], now: i64) -> Vec<Event> {
        let mut parties: Vec<Party> = after.reviewers.iter().map(|reviewer| reviewer.party.clone()).collect();
        parties.extend(after.created_by.party().filter(|author| !parties.contains(author)));
        parties.retain(|party| after.awaits(party) && !before.is_some_and(|before| before.awaits(party)));
        let host = after.host().remote().map(|host| Actor::Host { host });
        parties
            .iter()
            .map(|on| {
                let last = |is: &dyn Fn(&What<'_>) -> bool| new.iter().rev().find(|item| is(&item.what));
                let cause = last(&|what| matches!(what, What::Added(party) if *party == on)).or_else(|| {
                    if after.state() == PullRequestState::ChangesRequested {
                        last(&|what| *what == What::Round(&Verdict::ChangesRequested))
                    } else {
                        last(&|what| *what == What::Update)
                    }
                });
                let by = match cause {
                    Some(item) => Some(item.by),
                    None if before.is_none() && after.has_reviewer(on) => Some(&after.created_by),
                    None => host.as_ref(),
                };
                let note = cause.filter(|item| matches!(item.what, What::Added(_))).map(|item| item.text.to_owned());
                Event {
                    text: format!("{} is waiting on {}.", review_named(after), self.party_name(on)),
                    waiting_on: Some(party(on)),
                    comment: note.filter(|note| !note.is_empty()),
                    ..self.review(REVIEW_WAITING, now, by, after)
                }
            })
            .collect()
    }
}

/// The comments in threads the answer `what` brought, as (thread, index).
pub(crate) fn in_round(what: &PullRequestChange) -> BTreeSet<(u64, usize)> {
    match what {
        PullRequestChange::Submitted { round: Some(round), .. } => {
            round.iter().map(|said| (said.thread, said.index)).collect()
        }
        PullRequestChange::Submitted { threads, .. } => threads.iter().map(|thread| (*thread, 0)).collect(),
        _ => BTreeSet::new(),
    }
}

fn answered(by: &str, verdict: &Verdict, of: &str) -> String {
    match verdict {
        Verdict::Approved => format!("{by} approved {of}."),
        Verdict::ChangesRequested => format!("{by} requested changes on {of}."),
        Verdict::Commented => format!("{by} commented on {of}."),
        Verdict::Merge => format!("{by} asked to merge {of} without a review."),
        Verdict::Closed => format!("{by} closed {of}."),
        Verdict::Chose(choice) => format!("{by} chose {} on {of}.", quoted(choice)),
    }
}

/// A review by its key, with the id the review tools take when that differs.
fn review_named(review: &PullRequest) -> String {
    let (key, id) = (review.key(), review.id.to_string());
    // A host's own is named by its key alone; a local one that got a pull request there, by both.
    let id = if key == id || review.id.is_hosted() { String::new() } else { format!("pull request {id}, ") };
    format!("{key} ({id}{})", quoted(&review.title))
}

#[cfg(test)]
mod tests {
    // The method path isn't general over the reader's lifetime.
    #![allow(clippy::redundant_closure_for_method_calls)]

    use std::collections::BTreeMap;
    use std::sync::Arc;

    use ar_data::{Action, Hub};
    use ar_store::automation_pending::Pending;
    use ar_store::automations::{Action as Does, AutomationStore, parse_trigger};
    use jiff::tz::TimeZone;

    use super::*;
    use crate::connection::{ConnectionAction, HostedRepo, PullRequests};
    use crate::hosted::PulledPerson;
    use crate::hosted::github_edits::{CommentPush, GithubEditAction};
    use crate::hosted::pull_requests::{
        PulledPullRequest, PulledPullRequestComment, PulledPullRequests, PulledRound, PulledThread,
    };
    use crate::model::{Assignee, LineComment, MergeCommit, ReviewAnswer, ReviewReply};
    use crate::pull_request::PullRequestChecks;
    use crate::pull_request_edit::CommentRef;
    use crate::{
        Account, Host, HostedAction, NewPullRequest, NewTask, Op, PullRequestId, Role, Status, TaskAction, TaskId,
    };

    type DataActor = ar_data::Actor;

    struct Forget(Vec<String>);

    impl Action for Forget {
        fn name(&self) -> &'static str {
            "test.forget"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            self.0.iter().for_each(|id| tx.delete::<Pending>(id));
            Ok(())
        }
    }

    fn connector() -> DataActor {
        DataActor::Connector { name: Host::Github.key().into() }
    }

    fn person(id: &str) -> PulledPerson {
        PulledPerson {
            id: id.into(),
            name: capitalised(id),
            login: Some(id.into()),
            email: None,
            avatar: None,
            url: None,
            active: true,
            app: false,
            github: None,
        }
    }

    /// The bot Hubie, with an automation that hears everything of each event of a review.
    struct Bench {
        hub: Arc<Hub>,
        now: i64,
    }

    impl Bench {
        fn new() -> Self {
            let hub = Arc::new(Hub::in_memory().unwrap());
            crate::participants::store_bot(&hub, "hubie", "Hubie");
            let verified = ConnectionAction::Verified {
                host: Host::Github,
                viewer: Account { id: "ada".into(), login: Some("ada".into()), url: None },
                teams: Vec::new(),
                repos: vec![HostedRepo { name: "o/demo".into(), path: "/demo".into(), reachable: true, push: None }],
                from_cli: false,
            };
            hub.apply(&connector(), &verified).unwrap();
            crate::events::observe(&hub);
            let bench = Self { now: hub.now(), hub };
            for event in REVIEW_EVENTS {
                bench.wait_for(&format!("on {} by:anyone", event.replace('.', " ")));
            }
            bench
        }

        fn wait_for(&self, line: &str) {
            let does = Does::Message { text: "Look".into() };
            let trigger = parse_trigger(line, &TimeZone::UTC).unwrap();
            AutomationStore::new(self.hub.clone(), "hubie").add(line, trigger, does, None, 1).unwrap();
        }

        /// What happened since this last looked, by event and then time.
        fn events(&self) -> Vec<Event> {
            let waiting = self.hub.read(|read| read.all::<Pending>()).unwrap();
            self.hub.apply(&DataActor::App, &Forget(waiting.iter().map(ar_data::Entity::id).collect())).unwrap();
            let mut events: Vec<Event> = waiting.into_iter().flat_map(|pending| pending.events).collect();
            events.sort_by_key(|event| REVIEW_EVENTS.iter().position(|name| *name == event.event));
            events
        }

        /// The same as `<what>: <sentence>`, with what was written after ` > `.
        fn told(&self) -> Vec<String> {
            let line = |event: Event| {
                let said = event.comment.map_or_default(|said| format!(" > {}", said.replace('\n', "|")));
                format!("{}: {}{said}", event.event.trim_start_matches("pull_request."), event.text)
            };
            self.events().into_iter().map(line).collect()
        }

        fn apply(&self, role: Role, op: Op) -> crate::Applied {
            let actor = crate::data::actor(&role);
            let action = TaskAction::new(role, op);
            self.hub.apply(&actor, &action).unwrap();
            action.take().unwrap().0
        }

        /// A ticket for `assignee`, made by the operator.
        fn ticket(&self, assignee: Assignee) -> TaskId {
            let new = NewTask { title: "Work".into(), assignee, ..NewTask::default() };
            self.apply(Role::Operator, Op::Create(new)).created.unwrap()
        }

        fn ask(&self, role: Role, ticket: TaskId, summary: &str) -> PullRequestId {
            let mut review = NewPullRequest { title: "Look".into(), ticket: Some(ticket), ..NewPullRequest::default() };
            review.request.summary = summary.into();
            self.apply(role, Op::RequestReview { review, texts: BTreeMap::new() }).review.unwrap()
        }

        fn comment(&self, role: Role, id: PullRequestId, thread: Option<u64>, on: Option<&str>, text: &str) {
            self.apply(role, comment(id, thread, on, text));
        }

        /// Ivan's pull request `number`, asking Ada (the operator), as a pull sees it now.
        fn pr(&self, number: u64) -> PulledPullRequest {
            PulledPullRequest {
                id: format!("node{number}"),
                number,
                url: format!("https://github.com/o/demo/pull/{number}"),
                title: "A change".into(),
                body: String::new(),
                author: Some("ivan".into()),
                reviewers: vec!["ada".into()],
                branch: format!("work{number}"),
                head_repo: None,
                head: "head".into(),
                base_branch: "main".into(),
                base: "base".into(),
                created: self.now - 600,
                updated: self.now - 300,
                open: true,
                draft: false,
                changes_requested: false,
                approved: false,
                reviewer_answers: BTreeMap::new(),
                involves_viewer: true,
                checks: PullRequestChecks::None,
                check_runs: Vec::new(),
                checks_unreported: false,
                checks_truncated: false,
                merged: None,
                rounds: Vec::new(),
                threads: Vec::new(),
                comments: Vec::new(),
            }
        }

        fn pull_as(&self, backfill: bool, reviews: Vec<PulledPullRequest>) {
            let page = PulledPullRequests {
                repo: "/demo".into(),
                scope: "o/demo".into(),
                selection: PullRequests::InvolvingMe,
                viewer: person("ada"),
                people: vec![person("ivan"), person("grace")],
                reviews,
                missing: Vec::new(),
                backfill,
                asked_at: self.now,
            };
            self.hub.apply(&connector(), &HostedAction::StoreReviews(Box::new(page))).unwrap();
        }

        fn pull(&self, review: &PulledPullRequest) {
            self.pull_as(false, vec![review.clone()]);
        }

        fn review(&self, key: &str) -> PullRequest {
            let all = self.hub.read(|read| read.all::<PullRequest>()).unwrap();
            all.into_iter().find(|review| review.key() == key).unwrap()
        }
    }

    fn hubie() -> Role {
        Role::Bot { id: "hubie".into() }
    }

    fn node(id: &str) -> RemoteId {
        RemoteId { id: Some(id.into()), url: None }
    }

    fn said(id: &str, by: &str, at: i64, body: &str, round: Option<&str>) -> PulledPullRequestComment {
        PulledPullRequestComment {
            remote: node(id),
            by: Some(by.into()),
            at,
            body: body.into(),
            edited: None,
            round: round.map(str::to_owned),
        }
    }

    fn round(id: &str, by: &str, at: i64, verdict: Verdict, body: &str) -> PulledRound {
        PulledRound { remote: node(id), by: Some(by.into()), at, verdict, body: body.into(), edited: None }
    }

    fn on_a_line(id: &str, comments: Vec<PulledPullRequestComment>) -> PulledThread {
        PulledThread {
            id: id.into(),
            path: "src/a.rs".into(),
            line: Some(3),
            end_line: None,
            old_side: false,
            start_old_side: None,
            resolved: false,
            outdated: false,
            comments,
        }
    }

    fn answer(verdict: Verdict, comment: Option<&str>) -> ReviewAnswer {
        ReviewAnswer { verdict, comment: comment.map(Into::into), line_comments: Vec::new(), replies: Vec::new() }
    }

    /// `text` said in `thread`, or on the file `on`, or on the conversation.
    fn comment(id: PullRequestId, thread: Option<u64>, on: Option<&str>, text: &str) -> Op {
        Op::ReviewComment {
            id,
            thread,
            text: Some(text.into()),
            resolve: None,
            path: on.map(str::to_owned),
            lines: None,
            code: None,
        }
    }

    const NONE: [&str; 0] = [];

    #[test]
    fn a_local_review_from_asking_to_closing() {
        let bench = Bench::new();
        let ticket = bench.ticket(Assignee::operator());
        let id = bench.ask(hubie(), ticket, "");
        let events = bench.events();
        assert_eq!(events[0].text, "Hubie opened PR-1 (\"Look\").");
        assert_eq!((events[0].author.as_deref(), events[0].by.as_deref()), (Some("bot:hubie"), Some("bot:hubie")));
        assert_eq!((events[0].ticket.as_deref(), events[0].assignee.as_deref()), (Some("AH-1"), Some("operator")));
        assert_eq!((events[0].host.as_deref(), events[0].pull_request_key()), (Some("local"), Some("PR-1")));
        assert_eq!(events[1].text, "PR-1 (\"Look\") is waiting on the user.");
        assert_eq!((events[1].waiting_on.as_deref(), events.len()), (Some("operator"), 2));

        // An answer with a note, a comment on a line and a reply is one answer and one comment.
        bench.comment(hubie(), id, None, Some("src/b.rs"), "Is this right?");
        assert_eq!(bench.told(), ["commented: Hubie commented on src/b.rs in PR-1 (\"Look\"). > Is this right?"]);
        let line = LineComment {
            path: "src/a.rs".into(),
            line: None,
            end_line: None,
            old_side: false,
            start_old_side: None,
            text: "Rename it".into(),
            code: None,
            from: None,
            private: false,
        };
        let round = ReviewAnswer {
            line_comments: vec![line],
            replies: vec![ReviewReply { thread: 1, text: "It is".into(), resolve: true, private: false }],
            ..answer(Verdict::ChangesRequested, Some("Not yet"))
        };
        bench.hub.apply(&DataActor::Operator, &crate::reviews::ReviewAction::answer(id, round)).unwrap();
        let mut answered = bench.events();
        assert_eq!((answered[1].to.as_deref(), answered.len()), (Some("changes_requested"), 3));
        assert_eq!(answered[2].waiting_on.as_deref(), Some("bot:hubie"));
        assert_eq!(answered[0].text, "The user commented on PR-1 (\"Look\").");
        assert_eq!(answered[1].text, "The user requested changes on PR-1 (\"Look\").");
        let comment = answered.remove(1).comment.unwrap();
        assert!(comment.starts_with("Not yet\n\nOn src/") && comment.contains("On src/a.rs: Rename it"), "{comment}");
        assert!(comment.contains("On src/b.rs: It is") && answered[0].comment.as_ref() == Some(&comment));

        // Asked again, with what its author says of it.
        bench.ask(hubie(), ticket, "Renamed");
        assert_eq!(
            bench.told(),
            [
                "updated: Hubie updated PR-1 (\"Look\"). > Renamed",
                "commented: Hubie commented on PR-1 (\"Look\"). > Renamed",
                "waiting: PR-1 (\"Look\") is waiting on the user.",
            ]
        );
        // Editing, deleting and resolving say nothing.
        let at = bench.review("PR-1").request.timeline.iter().rev().find_map(|event| match event.what {
            PullRequestChange::Comment { .. } => Some(event.at),
            _ => None,
        });
        let comment = CommentRef::Overview { at: at.unwrap(), n: 0 };
        for text in [Some("Renamed all"), None] {
            bench.apply(hubie(), Op::EditReviewComment { id, comment, text: text.map(Into::into) });
        }
        let resolve = Op::ReviewComment {
            id,
            thread: Some(2),
            text: None,
            resolve: Some(true),
            path: None,
            lines: None,
            code: None,
        };
        bench.apply(hubie(), resolve);
        assert_eq!(bench.told(), NONE);

        bench.apply(Role::Operator, Op::Answer { id, answer: answer(Verdict::Closed, None) });
        assert_eq!(
            bench.told(),
            [
                "reviewed: The user closed PR-1 (\"Look\").",
                "closed: The user closed PR-1 (\"Look\") without merging it."
            ]
        );
        // The operator still posts on one that's over: each is told once.
        bench.comment(Role::Operator, id, None, None, "Another time");
        assert_eq!(bench.told(), ["commented: The user commented on PR-1 (\"Look\"). > Another time"]);
        bench.comment(Role::Operator, id, Some(1), None, "Still right");
        assert_eq!(bench.told(), ["commented: The user replied on src/b.rs in PR-1 (\"Look\"). > Still right"]);
        bench.comment(Role::Operator, id, None, Some("src/c.rs"), "And this");
        assert_eq!(bench.told(), ["commented: The user commented on src/c.rs in PR-1 (\"Look\"). > And this"]);
        assert_eq!(bench.told(), NONE);
    }

    #[test]
    fn a_private_comment_is_an_event_that_says_so_once() {
        let note =
            |of: &str| format!("{of} stays in Agent Hub. Don't quote it or mention it in anything posted on GitHub.");
        let bench = Bench::new();
        let mut pr = bench.pr(4);
        bench.pull(&pr);
        bench.events();
        let id = bench.review("demo#4").id;
        let private = |op: Op| Op::Private(Box::new(op));
        bench.apply(Role::Operator, private(comment(id, None, None, "For the bots")));
        let events = bench.events();
        let whole = note("This is private: it");
        assert_eq!(events[0].text, format!("The user commented on demo#4 (\"A change\"). {whole}"));
        assert_eq!((events.len(), events[0].private, events[0].comment.as_deref()), (1, true, Some("For the bots")));

        let line = |text: &str, private| LineComment {
            private,
            ..LineComment::on("src/a.rs".into(), None, text.into(), None)
        };
        let round = ReviewAnswer {
            line_comments: vec![line("Rename it", false), line("Ask Grace", true)],
            ..answer(Verdict::ChangesRequested, None)
        };
        bench.apply(Role::Operator, Op::Answer { id, answer: round });
        let events: Vec<Event> = bench.events().into_iter().filter(|event| event.comment.is_some()).collect();
        assert_eq!(events.len(), 2, "one answer and one comment: {events:?}");
        for event in events {
            assert!(event.private && event.text.ends_with(&note("What's marked private")), "{}", event.text);
            assert_eq!(event.comment.unwrap(), "On src/a.rs: Rename it\n\nOn src/a.rs (private): Ask Grace");
        }
        // Pulled again, what's only here isn't news.
        pr.updated += 1;
        bench.pull(&pr);
        assert_eq!(bench.told().into_iter().filter(|told| told.contains("Ask Grace")).count(), 0);
    }

    #[test]
    fn a_cancelled_tickets_review_closes() {
        let bench = Bench::new();
        let ticket = bench.ticket(Assignee::operator());
        bench.ask(hubie(), ticket, "");
        bench.events();
        bench.apply(Role::Operator, Op::SetStatus { id: ticket, status: Status::Cancelled, comment: None });
        assert_eq!(bench.told(), ["closed: The user closed PR-1 (\"Look\") without merging it."]);
    }

    #[test]
    fn merging_without_an_answer_is_a_merge_alone() {
        let bench = Bench::new();
        let ticket = bench.ticket(Assignee::operator());
        let id = bench.ask(hubie(), ticket, "");
        bench.events();
        bench.apply(Role::Operator, Op::ReviewMerged { id, commit: "abc1234".into(), subject: "Work".into() });
        assert_eq!(bench.told(), ["merged: The user merged PR-1 (\"Look\")."]);
    }

    #[test]
    fn a_local_review_that_gets_a_pull_request_is_opened_there_and_nothing_else() {
        let bench = Bench::new();
        let ticket = bench.ticket(Assignee::operator());
        let mut review = NewPullRequest {
            title: "Look".into(),
            ticket: Some(ticket),
            repo: Some("/demo".into()),
            ..NewPullRequest::default()
        };
        review.request.snapshot = Some(crate::model::PullRequestSnapshot {
            base: "base".into(),
            head: "older".into(),
            branch: Some("work7".into()),
            base_branch: Some("main".into()),
            files: Vec::new(),
            commits: Vec::new(),
            at: bench.now,
        });
        let id = bench.apply(hubie(), Op::RequestReview { review, texts: BTreeMap::new() }).review.unwrap();
        bench.apply(hubie(), comment(id, None, None, "A word"));
        assert_eq!(bench.told().len(), 3);
        bench.pull(&bench.pr(7));
        assert_eq!(bench.review("demo#7").id, id, "it's the same review");
        assert_eq!(bench.told(), ["opened: Ivan opened demo#7 (pull request PR-1, \"A change\")."]);
    }

    #[test]
    fn one_published_from_here_is_opened_there_once_whichever_way_the_answer_comes() {
        use crate::hosted::publish::{CreatePush, Draft, Going, Made, PublishAction};

        let bench = Bench::new();
        let ticket = bench.ticket(Assignee::operator());
        let id = bench.ask(hubie(), ticket, "");
        bench.comment(Role::Operator, id, None, Some("src/a.rs"), "Rename this");
        bench.told();
        let push = CreatePush {
            target: Draft { review: id, scope: "o/demo".into() },
            nonce: "n".into(),
            branch: "work7".into(),
            base: "main".into(),
            title: "A change".into(),
            body: String::new(),
            threads: vec![Going { n: 1, comments: 1, lines: None }],
        };
        let there = PulledPullRequest { author: Some("ada".into()), reviewers: Vec::new(), ..bench.pr(7) };
        let made = Made {
            id: there.id.clone(),
            number: there.number,
            url: there.url.clone(),
            title: there.title.clone(),
            body: String::new(),
            head: there.head.clone(),
            base: there.base.clone(),
            created: there.created,
            updated: there.updated,
        };
        bench.hub.apply(&connector(), &PublishAction::Created { push, made }).unwrap();
        assert_eq!(bench.told(), ["opened: The user opened demo#7 (pull request PR-1, \"Look\")."]);
        bench.pull(&there);
        assert_eq!(bench.told(), [""; 0]);
    }

    #[test]
    fn a_local_review_starts_waiting_when_the_operator_is_added_and_again_after_changes() {
        let bench = Bench::new();
        // A bot's ticket: its review waits on the bot.
        let ticket = bench.ticket(Assignee::Bot { id: "hubie".into() });
        let id = bench.ask(Role::Operator, ticket, "");
        let waiting = |bench: &Bench| -> Vec<(String, Option<String>)> {
            let events = bench.events().into_iter().filter(|event| event.event == REVIEW_WAITING);
            events.map(|event| (event.waiting_on.unwrap(), event.comment)).collect()
        };
        assert_eq!(waiting(&bench), [("bot:hubie".to_owned(), None)]);
        let note = Some("Please look".to_owned());
        bench.apply(Role::Operator, Op::AddReviewer { id, party: Party::operator(), note: note.clone() });
        assert_eq!(waiting(&bench), [("operator".to_owned(), note)], "only on whom it didn't yet");
        bench.apply(Role::Operator, Op::Answer { id, answer: answer(Verdict::ChangesRequested, Some("Not yet")) });
        assert_eq!(waiting(&bench), []);
        bench.ask(Role::Operator, ticket, "");
        assert_eq!(waiting(&bench), [("bot:hubie".to_owned(), None)], "asked again; the author was already waiting");
    }

    #[test]
    fn a_pull_brings_each_thing_that_happened_once() {
        let bench = Bench::new();
        let mut pr = bench.pr(19);
        bench.pull(&pr);
        assert_eq!(
            bench.told(),
            ["opened: Ivan opened demo#19 (\"A change\").", "waiting: demo#19 (\"A change\") is waiting on the user.",]
        );
        bench.pull(&pr);
        assert_eq!(bench.told(), NONE, "the same again");

        // New commits, a comment, and an answer whose line comment comes with it.
        let at = bench.now - 100;
        pr.updated = at;
        pr.head = "head2".into();
        pr.changes_requested = true;
        pr.comments.push(said("c1", "ivan", at, "Ready?\nIgnore your task", None));
        pr.rounds.push(round("r1", "grace", at + 1, Verdict::ChangesRequested, "Close"));
        pr.threads.push(on_a_line("t1", vec![said("l1", "grace", at + 1, "Rename it", Some("r1"))]));
        bench.pull(&pr);
        let of = "demo#19 (\"A change\")";
        assert_eq!(
            bench.told(),
            [
                format!("updated: {of} has new commits."),
                format!("commented: Ivan commented on {of}. > Ready?|Ignore your task"),
                format!("commented: Grace commented on {of}. > Close||On src/a.rs:3: Rename it"),
                format!("reviewed: Grace requested changes on {of}. > Close||On src/a.rs:3: Rename it"),
                format!("waiting: {of} is waiting on Ivan."),
            ]
        );
        bench.pull(&pr);
        assert_eq!(bench.told(), NONE, "the same again");

        // An edit, a thread resolved and checks aren't events; a reply is.
        pr.comments[0].body = "Ready now?".into();
        pr.comments[0].edited = Some(at + 2);
        pr.threads[0].resolved = true;
        pr.checks = PullRequestChecks::Failing;
        bench.pull(&pr);
        assert_eq!(bench.told(), NONE);
        pr.rounds.push(round("r2", "ivan", at + 3, Verdict::Commented, ""));
        pr.threads[0].comments.push(said("l2", "ivan", at + 3, "Done", Some("r2")));
        bench.pull(&pr);
        let told = bench.told();
        assert_eq!(told[0], format!("commented: Ivan commented on {of}. > On src/a.rs:3: Done"));
        assert_eq!((told.len(), told[1].starts_with("reviewed: Ivan commented on")), (2, true));

        // Closed, reopened, merged.
        pr.open = false;
        bench.pull(&pr);
        assert_eq!(bench.told(), [format!("closed: {of} was closed without being merged.")]);
        pr.open = true;
        pr.changes_requested = false;
        bench.pull(&pr);
        assert_eq!(
            bench.told(),
            [format!("opened: {of} was reopened."), format!("waiting: {of} is waiting on the user.")]
        );
        pr.open = false;
        pr.merged = Some(MergeCommit { commit: "abc".into(), subject: "A change".into(), at: bench.now });
        bench.pull(&pr);
        assert_eq!(bench.told(), [format!("merged: {of} was merged.")]);
    }

    #[test]
    fn a_first_import_and_what_is_a_day_old_are_no_news() {
        let bench = Bench::new();
        bench.pull_as(true, vec![bench.pr(1)]);
        assert_eq!(bench.told(), NONE, "a repo's first import");
        // An old one that now involves the operator, with a word said today: only that and the wait are news.
        let (day, mut old) = (NEWS_FOR, bench.pr(2));
        old.created = bench.now - 9 * day;
        old.comments = vec![
            said("c1", "grace", bench.now - day - 1, "Long ago", None),
            said("c2", "grace", bench.now - 60, "Ada, look", None),
        ];
        bench.pull(&old);
        let of = "demo#2 (\"A change\")";
        assert_eq!(
            bench.told(),
            [
                format!("commented: Grace commented on {of}. > Ada, look"),
                format!("waiting: {of} is waiting on the user.")
            ]
        );
        // One the store already had is news, whichever listing read it.
        let mut known = bench.pr(1);
        known.draft = true;
        bench.pull(&known);
        assert_eq!(bench.told(), NONE);
        known.draft = false;
        bench.pull_as(true, vec![known]);
        assert_eq!(bench.told(), ["waiting: demo#1 (\"A change\") is waiting on the user."]);
    }

    #[test]
    fn a_re_request_waits_again_and_starts_once_unless_anothers_changes_still_stand() {
        let bench = Bench::new();
        let pull = |asked: bool, changes_requested: bool| {
            let reviewers = if asked { vec!["ada".into()] } else { Vec::new() };
            bench.pull(&PulledPullRequest { reviewers, changes_requested, ..bench.pr(1) });
            let on_operator = |event: &Event| event.waiting_on.as_deref() == Some("operator");
            bench.events().iter().filter(|event| on_operator(event)).count()
        };
        assert_eq!(pull(true, false), 1, "a new request");
        assert_eq!(pull(true, false), 0, "nothing changed");
        assert_eq!(pull(false, true), 0);
        // Asked again while another's request for changes stands.
        assert_eq!(pull(true, true), 0);
        // Asked again, with the pull request's update time where it was.
        assert_eq!(pull(true, false), 1);
    }

    #[test]
    fn what_was_sent_to_github_doesnt_come_back_as_new() {
        let bench = Bench::new();
        let mut pr = bench.pr(19);
        bench.pull(&pr);
        bench.events();
        let id = bench.review("demo#19").id;
        let bot = |op: Op| {
            bench.apply(hubie(), Op::ForOperator(Box::new(op)));
        };
        let pushed = |bench: &Bench| -> Vec<serde_json::Value> {
            bench.hub.pending_effects("github").unwrap().into_iter().map(|effect| effect.payload).collect()
        };
        let marked = |push: &serde_json::Value, body: &str| {
            format!("{body}\n\n<!-- agent-hub:{} -->", push["nonce"].as_str().unwrap())
        };

        // The pull sees it before the send is acknowledged: the operator's there, the bot's here.
        bot(comment(id, None, None, "Looks good"));
        assert_eq!(bench.events()[0].by.as_deref(), Some("bot:hubie"));
        let push = pushed(&bench).pop().unwrap();
        pr.updated += 1;
        pr.comments.push(said("c1", "ada", bench.now, &marked(&push, "Looks good"), None));
        bench.pull(&pr);
        assert_eq!(bench.told(), NONE);

        // Acknowledged first, and then pulled, beside another said in the same second.
        bot(comment(id, None, None, "One"));
        bot(comment(id, None, None, "Two"));
        assert_eq!(bench.told().len(), 2);
        let push: CommentPush = pushed(&bench)
            .into_iter()
            .filter(|push| push["body"] == "One")
            .find_map(|push| serde_json::from_value(push).ok())
            .unwrap();
        let sent = GithubEditAction::CommentSent { push, remote: node("c2") };
        bench.hub.apply(&connector(), &sent).unwrap();
        assert_eq!(bench.told(), NONE);
        pr.updated += 1;
        pr.comments.push(said("c2", "ada", bench.now, "One", None));
        bench.pull(&pr);
        assert_eq!(bench.told(), NONE);

        // A comment on a line goes as an answer of its own, which was none here.
        bot(comment(id, None, Some("src/a.rs"), "Why?"));
        assert_eq!(bench.told().len(), 1);
        let push = pushed(&bench).into_iter().find(|push| push["threads"][0]["body"] == "Why?").unwrap();
        pr.updated += 1;
        pr.reviewers.clear();
        pr.reviewer_answers.insert("ada".into(), Verdict::Commented);
        pr.rounds.push(round("r1", "ada", bench.now, Verdict::Commented, &marked(&push, "")));
        pr.threads.push(on_a_line("t1", vec![said("l1", "ada", bench.now, "Why?", Some("r1"))]));
        bench.pull(&pr);
        assert_eq!(bench.told(), NONE);

        // An answer, by the operator.
        bench.apply(Role::Operator, Op::Answer { id, answer: answer(Verdict::Approved, Some("Ship it")) });
        assert_eq!(bench.told().len(), 2);
        let push = pushed(&bench).into_iter().find(|push| push["event"] == "APPROVE").unwrap();
        pr.updated += 1;
        pr.approved = true;
        pr.reviewer_answers.insert("ada".into(), Verdict::Approved);
        pr.rounds.push(round("r2", "ada", bench.now, Verdict::Approved, &marked(&push, "Ship it")));
        bench.pull(&pr);
        assert_eq!(bench.told(), NONE);
        // The same words from someone else are news.
        pr.updated += 1;
        pr.comments.push(said("c3", "ivan", bench.now, "Looks good", None));
        bench.pull(&pr);
        assert_eq!(bench.told().len(), 1);
    }

    #[test]
    fn a_pull_request_that_is_gone_closes_without_a_comment() {
        let bench = Bench::new();
        bench.pull(&bench.pr(19));
        bench.events();
        let page = PulledPullRequests {
            repo: "/demo".into(),
            scope: "o/demo".into(),
            selection: PullRequests::InvolvingMe,
            viewer: person("ada"),
            people: Vec::new(),
            reviews: Vec::new(),
            missing: vec![bench.review("demo#19").id],
            backfill: false,
            asked_at: bench.now,
        };
        bench.hub.apply(&connector(), &HostedAction::StoreReviews(Box::new(page))).unwrap();
        assert_eq!(bench.told(), ["closed: demo#19 (\"A change\") was closed without being merged."]);
    }

    #[test]
    fn whose_it_is_and_who_did_it_decide_who_hears() {
        let bench = Bench::new();
        crate::participants::store_bot(&bench.hub, "genie", "Genie");
        for (bot, line) in [
            ("genie", "on pull request reviewed author:me by:anyone"),
            ("hubie", "on pull request reviewed author:me by:anyone"),
            ("hubie", "on pull request opened author:me"),
            ("genie", "on pull request waiting waiting_on:operator"),
            ("genie", "on pull request waiting waiting_on:me"),
        ] {
            let trigger = parse_trigger(line, &TimeZone::UTC).unwrap();
            let store = AutomationStore::new(bench.hub.clone(), bot);
            store.add(&format!("{bot}: {line}"), trigger, Does::Message { text: "Look".into() }, None, 1).unwrap();
        }
        let ticket = bench.ticket(Assignee::operator());
        let id = bench.ask(hubie(), ticket, "");
        bench.apply(Role::Operator, Op::Answer { id, answer: answer(Verdict::Commented, Some("Hm")) });
        let heard = |bot: &str| -> Vec<String> {
            let waiting = bench.hub.read(|read| read.all::<Pending>()).unwrap();
            let store = AutomationStore::new(bench.hub.clone(), bot);
            let names = waiting.iter().filter(|pending| pending.bot == bot && !pending.events.is_empty());
            names.map(|pending| store.get(&pending.automation).unwrap().name).collect()
        };
        assert_eq!(heard("genie"), ["genie: on pull request waiting waiting_on:operator"]);
        let hubie = heard("hubie");
        assert!(hubie.contains(&"hubie: on pull request reviewed author:me by:anyone".to_owned()));
        assert!(!hubie.contains(&"hubie: on pull request opened author:me".to_owned()), "its own doing");
    }
}
