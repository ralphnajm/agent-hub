//! Ticket, review and document references in chat: a ticket by its key (`AH-12`), a
//! pull request by its key (`PR-3`), a document by its key (`DOC-4`). The forms from before keys still link, as old
//! threads and agents' transcripts keep them: a ticket's `t12`, a review's
//! `Review r3`, and `Review t71` for the task id it had when reviews were
//! tasks, which still names it. A key on a host (`WW-9512` on Linear,
//! `repo#123` for a GitHub pull request) links only when it names a ticket or
//! review Agent Hub has ([`HostedKeys`]), so `ISO-9001` and `UTF-8` stay text.

use std::sync::LazyLock;

use regex::Regex;

use super::Link;
use crate::ui::documents::Documents;
use ar_tasks::documents::DocId;
use ar_tasks::hosted_keys::{HostedKeys, HostedTarget};
use ar_tasks::{PullRequestId, PullRequestRef, TaskId, Tasks};

const SCHEME: &str = "agent-hub:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reference {
    Ticket(TaskId),
    Review(PullRequestRef),
    Document(DocId),
}

impl Reference {
    pub(super) fn from_url(url: &str, keys: &HostedKeys) -> Option<Self> {
        let (kind, id) = url.strip_prefix("agent-hub://")?.split_once('/')?;
        // Exactly as the app writes them (`AH-12`, `PR-3`), or wrote them before (`CR-3`, `t12`, `r3`).
        let digits = |prefix: &str| {
            id.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
        };
        match kind {
            "ticket" if digits(TaskId::PREFIX) || digits("t") => Some(Self::Ticket(id.parse().ok()?)),
            "document" if digits(DocId::PREFIX) => Some(Self::Document(id.parse().ok()?)),
            "review" | "pull-request"
                if PullRequestId::PREFIXES.iter().any(|prefix| digits(prefix)) || digits("r") || digits("t") =>
            {
                Some(Self::Review(id.parse().ok()?))
            }
            // A key on a host, as the ticket or review it names.
            "ticket" | "review" | "pull-request" => match (kind, keys.get(id)?) {
                ("ticket", HostedTarget::Ticket(task)) => Some(Self::Ticket(task)),
                ("review" | "pull-request", HostedTarget::Review(review)) => {
                    Some(Self::Review(PullRequestRef::Id(review)))
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn is_internal(url: &str) -> bool {
        url.get(..SCHEME.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(SCHEME))
    }

    fn url(self) -> String {
        match self {
            Self::Ticket(id) => format!("agent-hub://ticket/{id}"),
            Self::Review(id) => format!("agent-hub://pull-request/{id}"),
            Self::Document(key) => format!("agent-hub://document/{key}"),
        }
    }

    /// Whether what it names is among `tasks` or the library `documents` shows.
    pub(super) fn exists(self, tasks: &Tasks, documents: &Documents) -> bool {
        match self {
            Self::Ticket(id) => tasks.get(id).is_some(),
            Self::Review(name) => tasks.review_named(name).is_some(),
            Self::Document(key) => documents.has(key),
        }
    }
}

// Consume URLs and paths before looking for IDs, so a component of a URL
// or a filename does not become a reference of its own. A key is taken
// whole, with whatever is joined to it by dashes, so that only `AH-12`
// and `PR-3` themselves link, and other keys only when [`HostedKeys`] has
// them: not the `AH-12` in `X-AH-12`.
static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        \b[\w+.-]+://[^\s<>]+
        | [\w.-]*(?:/[\w./-]+)+
        | \b(?i:review|pull[\t\x20]+request)(?:[\t\x20]+|:)(?<review>[tr][0-9]+|(?:CR|PR)-[0-9]+)\b
        | \b(?<key>[A-Za-z][\w-]*-[0-9]+)\b
        | \b(?<ticket>t[0-9]+)\b
        | \b(?<pull>[\w.-]+\#[0-9]+)\b
    ",
    )
    .expect("chat reference regex")
});

pub(super) fn find<'a>(text: &'a str, keys: &'a HostedKeys) -> impl Iterator<Item = Link> + 'a {
    REFERENCE.captures_iter(text).filter_map(|capture| {
        let whole = capture.get(0)?;
        if let Some(id) = capture.name("review") {
            return Some(Link { range: whole.range(), url: Reference::Review(id.as_str().parse().ok()?).url() });
        }
        // A reference alone can end a sentence, but t12.rs is a filename.
        if text[whole.end()..].strip_prefix('.').is_some_and(|ext| ext.starts_with(char::is_alphanumeric)) {
            return None;
        }
        if let Some(pull) = capture.name("pull") {
            return hosted(pull.as_str(), keys).map(|url| Link { range: whole.range(), url });
        }
        let target = if let Some(key) = capture.name("key") {
            let (prefix, _) = key.as_str().rsplit_once('-')?;
            match prefix {
                "AH" => Reference::Ticket(key.as_str().parse().ok()?),
                "CR" => Reference::Review(PullRequestRef::Id(key.as_str().parse().ok()?)),
                // A Linear team can be keyed `PR`: its ticket links where no local pull request is numbered so.
                "PR" => {
                    let id: PullRequestId = key.as_str().parse().ok()?;
                    match hosted(key.as_str(), keys) {
                        Some(url) if !keys.has_local(id.number()) => {
                            return Some(Link { range: whole.range(), url });
                        }
                        _ => Reference::Review(PullRequestRef::Id(id)),
                    }
                }
                "DOC" => Reference::Document(key.as_str().parse().ok()?),
                _ => return hosted(key.as_str(), keys).map(|url| Link { range: whole.range(), url }),
            }
        } else {
            Reference::Ticket(capture.name("ticket")?.as_str().parse().ok()?)
        };
        Some(Link { range: whole.range(), url: target.url() })
    })
}

/// The link to the ticket or review the hosted key `word` names, if there is one.
fn hosted(word: &str, keys: &HostedKeys) -> Option<String> {
    Some(match keys.get(word)? {
        HostedTarget::Ticket(_) => format!("agent-hub://ticket/{word}"),
        HostedTarget::Review(_) => format!("agent-hub://pull-request/{word}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> HostedKeys {
        HostedKeys::of([
            ("WW-9512", HostedTarget::Ticket(TaskId::hosted(1))),
            ("agent-review#123", HostedTarget::Review(PullRequestId::hosted(1))),
        ])
    }

    fn found(text: &str) -> Vec<(&str, Option<Reference>)> {
        let keys = HostedKeys::default();
        find(text, &keys).map(|link| (&text[link.range], Reference::from_url(&link.url, &keys))).collect()
    }

    #[test]
    fn links_ticket_review_and_document_keys_and_no_other_tracker_keys() {
        let text = "AH-155 and CR-9, for WW-9512 and LIN-12; X-AH-12, AH-12-3, ah-4 and cr-5 don't. \
                    Review CR-10. AH-7.rs src/AH-8 https://host/CR-9 `AH-11` (AH-12), AH-13, DOC-2, doc-3, DOC-0.";
        assert_eq!(
            found(text),
            [
                ("AH-155", Some(Reference::Ticket(TaskId(155)))),
                ("CR-9", Some(Reference::Review(PullRequestRef::Id(PullRequestId(9))))),
                ("Review CR-10", Some(Reference::Review(PullRequestRef::Id(PullRequestId(10))))),
                ("AH-11", Some(Reference::Ticket(TaskId(11)))),
                ("AH-12", Some(Reference::Ticket(TaskId(12)))),
                ("AH-13", Some(Reference::Ticket(TaskId(13)))),
                ("DOC-2", Some(Reference::Document(DocId(2)))),
            ]
        );
        // New links are written with the keys.
        let urls: Vec<String> =
            find("AH-155, CR-9, t3, Review r4, Review t5", &HostedKeys::default()).map(|link| link.url).collect();
        assert_eq!(
            urls,
            [
                "agent-hub://ticket/AH-155",
                "agent-hub://pull-request/PR-9",
                "agent-hub://ticket/AH-3",
                "agent-hub://pull-request/PR-4",
                "agent-hub://pull-request/t5"
            ]
        );
    }

    #[test]
    fn old_references_still_link() {
        let text = "é: t59, Review r3, Review t12, review:t13 and review T14. r4 t0x t59_file t12.rs src/t59 https://host/t59.";
        assert_eq!(
            found(text),
            [
                ("t59", Some(Reference::Ticket(TaskId(59)))),
                ("Review r3", Some(Reference::Review(PullRequestRef::Id(PullRequestId(3))))),
                // The id a review had as a task still names it.
                ("Review t12", Some(Reference::Review(PullRequestRef::Task(TaskId(12))))),
                ("review:t13", Some(Reference::Review(PullRequestRef::Task(TaskId(13)))))
            ]
        );
    }

    #[test]
    fn links_both_names_of_a_pull_request() {
        let keys = HostedKeys::default();
        for text in ["PR-9", "CR-9", "Review PR-9", "review:PR-9", "Pull request PR-9", "pull request r9"] {
            let links: Vec<_> = find(text, &keys).map(|link| Reference::from_url(&link.url, &keys)).collect();
            assert_eq!(links, [Some(Reference::Review(PullRequestRef::Id(PullRequestId(9))))], "{text}");
            assert_eq!(find(text, &keys).next().map(|link| &text[link.range]), Some(text), "linked whole");
        }
        for url in ["PR-9", "CR-9", "r9"]
            .iter()
            .flat_map(|id| [format!("agent-hub://pull-request/{id}"), format!("agent-hub://review/{id}")])
        {
            assert_eq!(
                Reference::from_url(&url, &keys),
                Some(Reference::Review(PullRequestRef::Id(PullRequestId(9)))),
                "{url}"
            );
        }
        assert_eq!(
            Reference::from_url("agent-hub://pull-request/agent-review#123", &known()),
            Some(Reference::Review(PullRequestRef::Id(PullRequestId::hosted(1))))
        );
        assert_eq!(find("pr-9 X-PR-9", &keys).count(), 0);
    }

    /// Clash 1: a Linear team keyed `PR` loses only to a local pull request of that number. Clash 2:
    /// `PR-123` is never a GitHub pull request's `repo#123`.
    #[test]
    fn a_local_pull_request_wins_over_a_linear_key_that_reads_the_same() {
        let linear = HostedKeys::of([
            ("PR-12", HostedTarget::Ticket(TaskId::hosted(1))),
            ("PR-13", HostedTarget::Ticket(TaskId::hosted(2))),
            ("app#123", HostedTarget::Review(PullRequestId::hosted(1))),
        ])
        .with_local([12]);
        let links: Vec<String> = find("PR-12 PR-13 PR-123", &linear).map(|link| link.url).collect();
        let local = |id: u64| Reference::Review(PullRequestRef::Id(PullRequestId(id))).url();
        assert_eq!(links, [local(12), "agent-hub://ticket/PR-13".to_owned(), local(123)]);
        assert_eq!(
            Reference::from_url("agent-hub://ticket/PR-12", &linear),
            Some(Reference::Ticket(TaskId::hosted(1))),
            "a link that says it's the ticket stays so"
        );
    }

    #[test]
    fn accepts_only_exact_internal_targets() {
        assert_eq!(
            Reference::from_url("agent-hub://ticket/AH-12", &HostedKeys::default()),
            Some(Reference::Ticket(TaskId(12)))
        );
        assert_eq!(
            Reference::from_url("agent-hub://review/CR-12", &HostedKeys::default()),
            Some(Reference::Review(PullRequestRef::Id(PullRequestId(12))))
        );
        assert_eq!(
            Reference::from_url("agent-hub://document/DOC-4", &HostedKeys::default()),
            Some(Reference::Document(DocId(4)))
        );
        // As they were written before keys.
        assert_eq!(
            Reference::from_url("agent-hub://ticket/t12", &HostedKeys::default()),
            Some(Reference::Ticket(TaskId(12)))
        );
        assert_eq!(
            Reference::from_url("agent-hub://review/r12", &HostedKeys::default()),
            Some(Reference::Review(PullRequestRef::Id(PullRequestId(12))))
        );
        assert_eq!(
            Reference::from_url("agent-hub://review/t12", &HostedKeys::default()),
            Some(Reference::Review(PullRequestRef::Task(TaskId(12))))
        );
        for url in [
            "agent-hub://review/t12?query",
            "agent-hub://ticket/r12",
            "agent-hub://ticket/12",
            "agent-hub://ticket/CR-12",
            "agent-hub://review/AH-12",
            "agent-hub://ticket/AH-",
            "agent-hub://ticket/WW-12",
            "agent-hub://ticket/ah-12",
            "agent-hub://review/t+12",
            "agent-hub://document/4",
            "agent-hub://document/AH-4",
            "agent-hub://ticket/DOC-4",
            "agent-hub://thread/t12",
            "https://review/t12",
        ] {
            assert_eq!(Reference::from_url(url, &HostedKeys::default()), None, "{url}");
        }
    }

    #[test]
    fn links_a_hosted_key_only_when_agent_hub_has_it() {
        let keys = known();
        let text = "See WW-9512, `WW-9512`, agent-review#123, ww-9512. Not ISO-9001, UTF-8, X-WW-9512, \
                    https://host/WW-9512, src/WW-9512, WW-9512.rs, other#5 or WW-1.";
        let links: Vec<_> = find(text, &keys).map(|link| (&text[link.range.clone()], link.url)).collect();
        assert_eq!(
            links,
            [
                ("WW-9512", "agent-hub://ticket/WW-9512".to_owned()),
                ("WW-9512", "agent-hub://ticket/WW-9512".to_owned()),
                ("agent-review#123", "agent-hub://pull-request/agent-review#123".to_owned()),
                ("ww-9512", "agent-hub://ticket/ww-9512".to_owned()),
            ]
        );
        assert_eq!(
            Reference::from_url("agent-hub://ticket/WW-9512", &keys),
            Some(Reference::Ticket(TaskId::hosted(1)))
        );
        assert_eq!(
            Reference::from_url("agent-hub://review/agent-review#123", &keys),
            Some(Reference::Review(PullRequestRef::Id(PullRequestId::hosted(1))))
        );
        // The kind in the link has to be what the key is.
        assert_eq!(Reference::from_url("agent-hub://review/WW-9512", &keys), None);
        assert_eq!(Reference::from_url("agent-hub://ticket/agent-review#123", &keys), None);
        assert_eq!(Reference::from_url("agent-hub://ticket/WW-1", &keys), None);
        assert_eq!(find("See WW-9512 and agent-review#123.", &HostedKeys::default()).count(), 0);
    }
}
