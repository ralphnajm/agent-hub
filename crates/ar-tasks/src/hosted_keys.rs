//! The keys of the tickets and reviews that live on a host (`WW-9514`,
//! `agent-review#123`), kept in memory so text can be checked for them
//! without the data layer or the network.

use std::collections::{HashMap, HashSet};

use crate::model::TaskId;
use crate::pull_request::PullRequestId;
use crate::tasks::Tasks;

/// What a hosted key names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedTarget {
    Ticket(TaskId),
    Review(PullRequestId),
}

/// Every key of a hosted ticket (and the keys it had before) and of a hosted
/// review, as of the [`Tasks`] it was built from. Keys match in any case.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedKeys {
    keys: HashMap<String, HostedTarget>,
    /// The numbers of the local pull requests, which win over a host's key that reads the same
    /// (a Linear team keyed `PR`).
    local: HashSet<u64>,
}

impl HostedKeys {
    pub fn from_tasks(tasks: &Tasks) -> Self {
        let mut keys: HashMap<String, HostedTarget> = HashMap::new();
        // Oldest first: where two tickets share an alias, the older keeps it.
        let mut found: Vec<_> = tasks.all().collect();
        found.sort_by_key(|task| task.id);
        for task in found {
            let own = task.remote.as_ref().and_then(|remote| remote.key.clone());
            for key in own.iter().chain(&task.aliases) {
                keys.entry(key.to_uppercase()).or_insert(HostedTarget::Ticket(task.id));
            }
        }
        for review in tasks.reviews() {
            if let Some(key) = review.remote.as_ref().and_then(|remote| remote.key.as_ref()) {
                keys.entry(key.to_uppercase()).or_insert(HostedTarget::Review(review.id));
            }
        }
        let local = tasks.reviews().filter(|review| !review.id.is_hosted()).map(|review| review.id.number());
        Self { keys, local: local.collect() }
    }

    /// The keys `known` lists, for tests of what reads them.
    pub fn of<'a>(known: impl IntoIterator<Item = (&'a str, HostedTarget)>) -> Self {
        let keys = known.into_iter().map(|(key, target)| (key.to_uppercase(), target)).collect();
        Self { keys, local: HashSet::new() }
    }

    /// As these, with the local pull requests numbered `numbers` kept too.
    #[must_use]
    pub fn with_local(mut self, numbers: impl IntoIterator<Item = u64>) -> Self {
        self.local.extend(numbers);
        self
    }

    /// Whether there's a local pull request numbered `number`.
    pub fn has_local(&self, number: u64) -> bool {
        self.local.contains(&number)
    }

    /// What `word` names, if it's a key Agent Hub has.
    pub fn get(&self, word: &str) -> Option<HostedTarget> {
        self.keys.get(&word.to_uppercase()).copied()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use crate::model::Task;
    use crate::pull_request::PullRequest;
    use crate::remote::{Host, Remote};

    use super::*;

    fn task(id: &str, key: &str, aliases: &[&str], deleted: bool) -> Task {
        let mut task: Task = serde_json::from_value(serde_json::json!({
            "id": id, "title": "Hosted", "created_by": {"type": "app"}, "created": 1, "updated": 1,
        }))
        .unwrap();
        task.remote = Some(Remote { key: Some(key.into()), ..Remote::new(Host::Linear, "work") });
        task.aliases = aliases.iter().map(ToString::to_string).collect();
        task.deleted = deleted;
        task
    }

    fn review(id: &str, key: &str) -> PullRequest {
        let mut review: PullRequest = serde_json::from_value(serde_json::json!({
            "id": id, "title": "Pull request", "on": {"type": "ticket", "ticket": "h1"},
            "created_by": {"type": "app"}, "created": 1, "updated": 1,
        }))
        .unwrap();
        review.remote = Some(Remote { key: Some(key.into()), ..Remote::new(Host::Github, "gh") });
        review
    }

    #[test]
    fn finds_hosted_tickets_and_reviews_by_their_keys_in_any_case() {
        let tasks = Tasks::new([task("h1", "WW-9514", &["OPS-7"], false), task("h2", "WW-1", &[], true)], 1)
            .with_reviews([review("q1", "agent-review#123")], 1);
        let keys = HostedKeys::from_tasks(&tasks);
        assert_eq!(keys.get("WW-9514"), Some(HostedTarget::Ticket(TaskId::hosted(1))));
        assert_eq!(keys.get("ww-9514"), Some(HostedTarget::Ticket(TaskId::hosted(1))));
        assert_eq!(keys.get("OPS-7"), Some(HostedTarget::Ticket(TaskId::hosted(1))), "a key it had");
        assert_eq!(keys.get("agent-review#123"), Some(HostedTarget::Review(PullRequestId::hosted(1))));
        assert_eq!(keys.get("WW-1"), None, "a deleted ticket");
        assert_eq!(keys.get("ISO-9001"), None);
        assert!(HostedKeys::default().get("WW-9514").is_none());
    }
}
