//! Which reviews wait on the operator, as last noted: how the app tells that one just started
//! to, whether it changed here or a pull brought it.
//!
//! Noting is one write, so each start is handed out once, and it's kept, so a restart hands out
//! none again. The first note only records what already waits, and so does a repo's first import
//! ([`imported`]): neither is news.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};

use crate::data::{invalid, load};
use crate::{ReviewId, Tasks};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Waiting {
    reviews: BTreeSet<ReviewId>,
}

const ID: &str = "operator";

impl Entity for Waiting {
    const KIND: &'static str = "review_waiting";
    fn id(&self) -> String {
        ID.to_owned()
    }
}

/// Those of trashed tickets too, so that restoring one isn't a start.
fn waiting_now(tasks: &Tasks) -> Waiting {
    Waiting { reviews: tasks.review_records().filter(|r| r.awaits_operator()).map(|r| r.id).collect() }
}

/// Whether what waits in `tasks` differs from what was noted: whether [`NoticeWaiting`] has
/// anything to do.
///
/// # Errors
/// The note can't be read.
pub fn changed(read: &Reader<'_>, tasks: &Tasks) -> Result<bool, Error> {
    Ok(read.get::<Waiting>(ID)? != Some(waiting_now(tasks)))
}

/// Notes `review`, just imported, as already waiting.
pub(crate) fn imported(tx: &mut Tx<'_>, review: ReviewId) -> Result<(), Refused> {
    // Nothing noted yet: the first note takes it in.
    if let Some(mut noted) = tx.read().get::<Waiting>(ID).map_err(invalid)?
        && noted.reviews.insert(review)
    {
        tx.put(&noted);
    }
    Ok(())
}

/// A review that started waiting on the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub id: ReviewId,
    /// What people call it: `CR-3`, or `agent-review#123`.
    pub key: String,
    pub title: String,
}

impl Started {
    /// It in a sentence, with the id the review tools take.
    pub fn note(&self) -> String {
        let id = self.id.to_string();
        let key = if self.key == id { String::new() } else { format!("{}, ", self.key) };
        format!("Review {id} ({key}{}) is waiting on the user.", self.title)
    }
}

/// Notes which reviews wait on the operator now; [`Self::take`] has those that started to.
#[derive(Debug, Default)]
pub struct NoticeWaiting {
    started: Mutex<Vec<Started>>,
}

impl NoticeWaiting {
    /// The reviews that started waiting, once applied.
    pub fn take(&self) -> Vec<Started> {
        std::mem::take(&mut self.started.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Action for NoticeWaiting {
    fn name(&self) -> &'static str {
        "review.notice_waiting"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !matches!(tx.actor(), Actor::App) {
            return Err(Refused::NotAllowed("Only the app notes which reviews wait".into()));
        }
        let tasks = load(&tx.read()).map_err(invalid)?;
        let (now, noted) = (waiting_now(&tasks), tx.read().get::<Waiting>(ID).map_err(invalid)?);
        if noted.as_ref() == Some(&now) {
            return Ok(());
        }
        if let Some(noted) = noted {
            let new = now.reviews.difference(&noted.reviews).filter_map(|id| tasks.review(*id));
            *self.started.lock().unwrap_or_else(PoisonError::into_inner) =
                new.map(|review| Started { id: review.id, key: review.key(), title: review.title.clone() }).collect();
        }
        tx.put(&now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::Hub;

    use super::*;
    use crate::connection::{ConnectionAction, HostedRepo, PullRequests};
    use crate::hosted::PulledPerson;
    use crate::hosted::reviews::{PulledReview, PulledReviews};
    use crate::model::{Assignee, ReviewAnswer, Verdict};
    use crate::review::{CodeReview, ReviewChecks};
    use crate::{Account, Host, HostedAction, NewReview, NewTask, Op, Party, Role, TaskAction};

    fn viewer() -> PulledPerson {
        PulledPerson {
            id: "ada".into(),
            name: "Ada".into(),
            login: Some("ada".into()),
            email: None,
            avatar: None,
            url: None,
            active: true,
        }
    }

    fn connector() -> Actor {
        Actor::Connector { name: Host::Github.key().into() }
    }

    fn connected() -> Hub {
        let hub = Hub::in_memory().unwrap();
        let verified = ConnectionAction::Verified {
            host: Host::Github,
            viewer: Account { id: "ada".into(), login: Some("ada".into()), url: None },
            teams: Vec::new(),
            repos: vec![HostedRepo { name: "o/demo".into(), path: "/demo".into(), reachable: true, push: None }],
            from_cli: false,
        };
        hub.apply(&connector(), &verified).unwrap();
        hub
    }

    /// Grace's pull request `number`, as a pull sees it: asking Ada, or waiting on Grace
    /// after Ada requested changes.
    fn pr(number: u64, asked: bool, changes_requested: bool) -> PulledReview {
        PulledReview {
            id: format!("node{number}"),
            number,
            url: format!("https://github.com/o/demo/pull/{number}"),
            title: "A change".into(),
            body: String::new(),
            author: Some("grace".into()),
            reviewers: if asked { vec!["ada".into()] } else { Vec::new() },
            branch: format!("work{number}"),
            head: "head".into(),
            base_branch: "main".into(),
            base: "base".into(),
            created: 1,
            updated: 2,
            open: true,
            draft: false,
            changes_requested,
            involves_viewer: true,
            checks: ReviewChecks::None,
            check_runs: Vec::new(),
            checks_unreported: false,
            checks_truncated: false,
            merged: None,
            rounds: Vec::new(),
            threads: Vec::new(),
            comments: Vec::new(),
        }
    }

    fn pull(hub: &Hub, backfill: bool, reviews: Vec<PulledReview>) {
        let page = PulledReviews {
            repo: "/demo".into(),
            scope: "o/demo".into(),
            selection: PullRequests::InvolvingMe,
            viewer: viewer(),
            people: Vec::new(),
            reviews,
            missing: Vec::new(),
            backfill,
            asked_at: 3,
        };
        hub.apply(&connector(), &HostedAction::StoreReviews(Box::new(page))).unwrap();
    }

    /// The keys of the reviews that started waiting since the last note.
    fn started(hub: &Hub) -> Vec<String> {
        let action = NoticeWaiting::default();
        hub.apply(&Actor::App, &action).unwrap();
        action.take().into_iter().map(|review| review.key).collect()
    }

    fn awaits(hub: &Hub, key: &str) -> bool {
        hub.read(|read| Ok(read.all::<CodeReview>()?.iter().any(|r| r.key() == key && r.awaits_operator()))).unwrap()
    }

    #[test]
    fn a_re_request_waits_again_and_starts_once_unless_anothers_changes_still_stand() {
        let hub = connected();
        assert_eq!(started(&hub), Vec::<String>::new());
        pull(&hub, false, vec![pr(1, true, false)]);
        assert_eq!(started(&hub), ["demo#1"], "a new request");
        pull(&hub, false, vec![pr(1, true, false)]);
        assert_eq!(started(&hub), Vec::<String>::new(), "nothing changed");
        pull(&hub, false, vec![pr(1, false, true)]);
        assert!(!awaits(&hub, "demo#1"));
        assert_eq!(started(&hub), Vec::<String>::new());
        // Asked again while another's request for changes stands.
        pull(&hub, false, vec![pr(1, true, true)]);
        assert!(!awaits(&hub, "demo#1"));
        assert_eq!(started(&hub), Vec::<String>::new());
        // Asked again, with the pull request's update time where it was.
        pull(&hub, false, vec![pr(1, true, false)]);
        assert!(awaits(&hub, "demo#1"));
        assert_eq!(started(&hub), ["demo#1"]);
        // A restart notes the same again.
        assert_eq!(started(&hub), Vec::<String>::new());
    }

    #[test]
    fn what_already_waited_and_a_first_import_start_nothing() {
        // Stored before anything was noted, as when the app is upgraded.
        let hub = connected();
        pull(&hub, false, vec![pr(1, true, false)]);
        assert_eq!(started(&hub), Vec::<String>::new());
        // A repo's first import, noted or not by the time the app looks.
        pull(&hub, true, vec![pr(2, true, false)]);
        assert_eq!(started(&hub), Vec::<String>::new());
        // A review the store already had is news, whichever listing read it.
        pull(&hub, false, vec![pr(3, false, true)]);
        pull(&hub, true, vec![pr(3, true, false)]);
        assert_eq!(started(&hub), ["demo#3"]);
    }

    #[test]
    fn a_local_review_starts_waiting_when_the_operator_is_added_and_again_after_changes() {
        let hub = Hub::in_memory().unwrap();
        assert_eq!(started(&hub), Vec::<String>::new());
        let apply = |role: Role, op: Op| {
            let actor = crate::data::actor(&role);
            let action = TaskAction::new(role, op);
            hub.apply(&actor, &action).unwrap();
            action.take().unwrap()
        };
        crate::participants::store_bot(&hub, "hubie", "Hubie");
        // A bot's ticket: its review waits on the bot.
        let new =
            NewTask { title: "Work".into(), assignee: Assignee::Bot { id: "hubie".into() }, ..NewTask::default() };
        let ticket = apply(Role::Operator, Op::Create(new)).1.all().last().unwrap().id;
        let request = || Op::RequestReview {
            review: NewReview { title: "Look".into(), ticket: Some(ticket), ..NewReview::default() },
            texts: std::collections::BTreeMap::new(),
        };
        let id = apply(Role::Operator, request()).0.review.unwrap();
        assert_eq!(started(&hub), Vec::<String>::new());
        apply(Role::Operator, Op::AddReviewer { id, party: Party::operator(), note: None });
        assert_eq!(started(&hub), [id.to_string()]);
        let answer = ReviewAnswer {
            verdict: Verdict::ChangesRequested,
            comment: Some("Not yet".into()),
            line_comments: Vec::new(),
            replies: Vec::new(),
        };
        hub.apply(&Actor::Operator, &crate::reviews::ReviewAction::answer(id, answer)).unwrap();
        assert_eq!(started(&hub), Vec::<String>::new());
        apply(Role::Operator, request());
        assert_eq!(started(&hub), [id.to_string()], "asked again");
    }
}
