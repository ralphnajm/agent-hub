//! Code reviews are pull requests now, and `CR-9` is `PR-9`. This rewrites the
//! old key, and the `agent-hub://review/…` links, in the text
//! `2026_12_10_ticket_and_review_keys` covered: local tickets' descriptions and
//! outcomes, their comments, and what local pull requests say.
//!
//! What lives on Linear or GitHub is skipped: changing only the copy here would
//! make it differ from the host's. Those names still link, as old keys always
//! do, and so do the ones left alone because they're in code, paths, other
//! URLs, branches or name no pull request there is. Conversations and agents'
//! transcripts are left as they were. Ids are kept (`r9`), so no row moves.
//!
//! The rows to look at are found by their text holding `CR-` and a digit or a
//! review link (a scan of tasks, comments and reviews).

use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Entity, Error, Refused, Tx};
use ar_tasks::data::HistoryEntry;
use ar_tasks::{PullRequest, PullRequestId, Task};

pub const SCRIPT: Script = Script { name: "2026_12_23_pull_request_keys", run };

/// The local tickets whose description or outcome may name one.
const TASKS: &str = "json_type(body, '$.remote') IS NULL \
     AND (json_extract(body, '$.purpose') GLOB '*CR-[0-9]*' \
     OR json_extract(body, '$.purpose') GLOB '*agent-hub://review/*' \
     OR json_extract(body, '$.outcome') GLOB '*CR-[0-9]*' \
     OR json_extract(body, '$.outcome') GLOB '*agent-hub://review/*')";
/// The comments in tickets' history that may name one.
const COMMENTS: &str = "json_extract(body, '$.change.type') = 'comment' \
     AND (json_extract(body, '$.change.text') GLOB '*CR-[0-9]*' \
     OR json_extract(body, '$.change.text') GLOB '*agent-hub://review/*')";
/// The local pull requests whose text may name one: [`review_texts`]'s fields.
const REVIEWS: &str = "json_type(body, '$.remote') IS NULL AND EXISTS (SELECT 1 FROM json_tree(body, '$.request') \
     WHERE type = 'text' AND key IN ('summary', 'text', 'comment', 'note') \
     AND (atom GLOB '*CR-[0-9]*' OR atom GLOB '*agent-hub://review/*'))";

/// URLs and paths whole first (so a part of one names nothing), then a key.
static OLD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        \b[\w+.-]+://[^\s<>]+
        | [\w.-]*(?:/[\w./-]+)+
        | \bCR-(?<key>[0-9]+)\b
    ",
    )
    .expect("old pull request key regex")
});

/// A link of the app's own to a review.
static OLD_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^agent-hub://review/(?<id>(?:CR-|[rt])[0-9]+)(?:$|[^\w?#/+-])").expect("old internal link")
});

/// A row as it is, read in full so every field survives.
macro_rules! row {
    ($name:ident, $kind:expr, |$row:ident| $id:expr) => {
        #[derive(Deserialize, Serialize)]
        #[serde(transparent)]
        struct $name(Value);

        impl Entity for $name {
            const KIND: &'static str = $kind;

            fn id(&self) -> String {
                let $row = &self.0;
                $id
            }
        }
    };
}

row!(TaskRow, Task::KIND, |row| row["id"].as_str().unwrap_or_default().to_owned());
row!(EntryRow, HistoryEntry::KIND, |row| format!(
    "{}.{:08}",
    row["task"].as_str().unwrap_or_default(),
    row["n"].as_u64().unwrap_or_default()
));
row!(ReviewRow, PullRequest::KIND, |row| row["id"].as_str().unwrap_or_default().to_owned());

/// The local pull requests there are, by number, and the task ids they had.
#[derive(Default)]
struct Names {
    numbers: HashSet<u64>,
    aliases: std::collections::HashMap<String, u64>,
}

impl Names {
    fn read(run: &Run<'_>) -> Result<Self, Error> {
        let reviews = run.read(|read| read.filter::<ReviewRow>("1", &[]))?;
        let mut names = Self::default();
        for row in reviews {
            let Some(id) = row.0["id"].as_str().and_then(|id| id.parse::<PullRequestId>().ok()) else { continue };
            if id.is_hosted() {
                continue;
            }
            names.numbers.insert(id.number());
            for alias in row.0["request"]["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                names.aliases.insert(alias.to_owned(), id.number());
            }
        }
        Ok(names)
    }

    /// The new key of the pull request numbered `number`, if there is one.
    fn key(&self, number: &str) -> Option<String> {
        let number: u64 = number.parse().ok()?;
        self.numbers.contains(&number).then(|| format!("PR-{number}"))
    }

    /// What a review link names: `CR-9`, `r9` or a former task id.
    fn linked(&self, id: &str) -> Option<String> {
        if let Some(number) = id.strip_prefix("CR-").or_else(|| id.strip_prefix('r')) {
            return self.key(number);
        }
        self.aliases.get(id).map(|number| format!("PR-{number}"))
    }
}

/// `markdown` with the pull requests it names by their old keys named as they
/// are now; `None` when nothing changes.
fn rewrite(markdown: &str, names: &Names) -> Option<String> {
    let mut out = String::with_capacity(markdown.len());
    let mut fence: Option<&str> = None;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"].into_iter().find(|marker| trimmed.starts_with(marker));
        match (fence, marker) {
            (None, Some(marker)) => fence = Some(marker),
            (Some(open), Some(marker)) if open == marker => fence = None,
            (None, None) => {
                rewrite_line(&mut out, line, names);
                continue;
            }
            _ => {}
        }
        out.push_str(line);
    }
    (out != markdown).then_some(out)
}

/// One line outside code blocks: between backticks is code, and the text of a
/// link that isn't the app's own to a pull request stays as it is.
fn rewrite_line(out: &mut String, line: &str, names: &Names) {
    let kept = existing_links(line);
    let parts: Vec<&str> = line.split('`').collect();
    let closed = parts.len() % 2 == 1;
    let mut offset = 0;
    for (index, part) in parts.iter().enumerate() {
        let at = offset;
        offset += part.len() + 1;
        if index > 0 {
            out.push('`');
        }
        let code = index % 2 == 1 && (closed || index + 1 < parts.len());
        if code {
            out.push_str(part);
            continue;
        }
        let mut last = 0;
        for capture in OLD.captures_iter(part) {
            let Some(whole) = capture.get(0) else { continue };
            let renamed = if let Some(number) = capture.name("key") {
                // A name joined to more by a dash or a dot is part of a name of something else.
                let joined = part[..whole.start()].ends_with(['-', '.']) || part[whole.end()..].starts_with('-');
                let file =
                    part[whole.end()..].strip_prefix('.').is_some_and(|ext| ext.starts_with(char::is_alphanumeric));
                let theirs = kept
                    .iter()
                    .any(|(range, review)| !review && range.start < at + whole.end() && at + whole.start() < range.end);
                (!joined && !file && !theirs)
                    .then(|| names.key(number.as_str()))
                    .flatten()
                    .map(|new| (whole.range(), new))
            } else {
                internal_link(whole.as_str(), names)
                    .map(|(range, new)| (whole.start() + range.start..whole.start() + range.end, new))
            };
            if let Some((range, new)) = renamed {
                out.push_str(&part[last..range.start]);
                out.push_str(&new);
                last = range.end;
            }
        }
        out.push_str(&part[last..]);
    }
}

/// The part of the app's link `url` to replace, and what with.
fn internal_link(url: &str, names: &Names) -> Option<(Range<usize>, String)> {
    let id = OLD_URL.captures(url)?.name("id")?;
    let new = names.linked(id.as_str())?;
    Some((0..id.end(), format!("agent-hub://pull-request/{new}")))
}

/// Where `line` has links already, `[text](target)` and `<scheme://…>`, and
/// whether each is one of the app's own to a review.
fn existing_links(line: &str) -> Vec<(Range<usize>, bool)> {
    let review = |range: &Range<usize>| line[range.clone()].contains("agent-hub://review/");
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(middle) = line[from..].find("](").map(|at| from + at) {
        let start = line[..middle].rfind('[').unwrap_or(middle);
        let end = line[middle..].find(')').map_or(line.len(), |at| middle + at + 1);
        found.push((start..end, review(&(middle..end))));
        from = end.max(middle + 2);
    }
    from = 0;
    while let Some(start) = line[from..].find('<').map(|at| from + at) {
        let Some(end) = line[start..].find('>').map(|at| start + at + 1) else { break };
        if line[start..end].contains("://") {
            found.push((start..end, review(&(start..end))));
        }
        from = end;
    }
    found
}

/// Rewrites the string at `value`, if it's one and changes; whether it did.
fn rewrite_value(value: &mut Value, names: &Names) -> bool {
    let Value::String(text) = value else { return false };
    let Some(new) = rewrite(text, names) else { return false };
    *text = new;
    true
}

/// A pull request's text the chat links in: its summary, items, threads'
/// comments, conversation's comments, reviewers' notes and its answer.
fn review_texts(review: &mut Value) -> Vec<&mut Value> {
    let Some(request) = review.get_mut("request").and_then(Value::as_object_mut) else { return Vec::new() };
    let mut texts = Vec::new();
    for (field, value) in request.iter_mut() {
        match field.as_str() {
            "summary" => texts.push(value),
            "items" => texts.extend(each(value).filter_map(|item| item.get_mut("text"))),
            "threads" => texts.extend(
                each(value)
                    .filter_map(|thread| thread.get_mut("comments"))
                    .flat_map(each)
                    .filter_map(|comment| comment.get_mut("text")),
            ),
            "timeline" => texts.extend(each(value).flat_map(|event| {
                let event = event.as_object_mut().into_iter().flatten();
                event.filter(|(key, _)| matches!(key.as_str(), "text" | "comment" | "note")).map(|(_, text)| text)
            })),
            "answer" => {
                let Some(answer) = value.as_object_mut() else { continue };
                for (field, value) in answer.iter_mut() {
                    match field.as_str() {
                        "comment" => texts.push(value),
                        "replies" | "line_comments" => {
                            texts.extend(each(value).filter_map(|said| said.get_mut("text")));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    texts
}

fn each(value: &mut Value) -> impl Iterator<Item = &mut Value> {
    value.as_array_mut().into_iter().flatten()
}

/// The rows whose text changes, rewritten.
#[derive(Default)]
struct Rename {
    tasks: Vec<TaskRow>,
    comments: Vec<EntryRow>,
    reviews: Vec<ReviewRow>,
}

impl Action for Rename {
    fn name(&self) -> &'static str {
        "tasks.pull_request_keys"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.tasks.iter().for_each(|row| tx.put(row));
        self.comments.iter().for_each(|row| tx.put(row));
        self.reviews.iter().for_each(|row| tx.put(row));
        Ok(())
    }
}

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let (tasks, comments, reviews) = run.read(|read| {
        Ok((
            read.filter::<TaskRow>(TASKS, &[])?,
            read.filter::<EntryRow>(COMMENTS, &[])?,
            read.filter::<ReviewRow>(REVIEWS, &[])?,
        ))
    })?;
    if tasks.is_empty() && comments.is_empty() && reviews.is_empty() {
        return Ok(0);
    }
    // A comment on a ticket that lives on a host is the host's too.
    let hosted: HashSet<String> = run
        .read(|read| read.filter::<TaskRow>("json_type(body, '$.remote') = 'object'", &[]))?
        .iter()
        .map(Entity::id)
        .collect();
    let names = Names::read(run)?;
    let mut rename = Rename::default();
    for mut task in tasks {
        let purpose = task.0.get_mut("purpose").is_some_and(|text| rewrite_value(text, &names));
        if task.0.get_mut("outcome").is_some_and(|text| rewrite_value(text, &names)) || purpose {
            rename.tasks.push(task);
        }
    }
    for mut entry in comments {
        if entry.0["task"].as_str().is_some_and(|task| hosted.contains(task)) {
            continue;
        }
        let text = entry.0.get_mut("change").and_then(|change| change.get_mut("text"));
        if text.is_some_and(|text| rewrite_value(text, &names)) {
            rename.comments.push(entry);
        }
    }
    for mut review in reviews {
        let mut changed = false;
        for text in review_texts(&mut review.0) {
            changed |= rewrite_value(text, &names);
        }
        if changed {
            rename.reviews.push(review);
        }
    }
    let count = rename.tasks.len() + rename.comments.len() + rename.reviews.len();
    if count > 0 {
        run.apply(&rename)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use serde_json::json;

    use super::*;

    #[test]
    fn renames_the_keys_and_links_and_leaves_the_rest() {
        let names = Names { numbers: [3, 9].into(), aliases: [("t71".to_owned(), 9)].into() };
        let cases = [
            ("See CR-9, (CR-3) and Review CR-9's.", "See PR-9, (PR-3) and Review PR-9's."),
            (
                "[CR-9](agent-hub://review/CR-9), <agent-hub://review/r3> and agent-hub://review/t71.",
                "[PR-9](agent-hub://pull-request/PR-9), <agent-hub://pull-request/PR-3> and agent-hub://pull-request/PR-9.",
            ),
            ("[the review](agent-hub://review/CR-9)", "[the review](agent-hub://pull-request/PR-9)"),
            // Unknown keys, code, paths, branches, other links and what's already renamed.
            ("CR-99, cr-9 and agent-hub://review/CR-99", ""),
            ("`CR-9`, src/CR-9/a.rs, CR-9.rs, https://host/CR-9, [CR-9](https://x.test)", ""),
            ("```\nCR-9\n```", ""),
            ("fix-CR-9, CR-9-old, v2.CR-9", ""),
            ("PR-9 and agent-hub://pull-request/PR-9", ""),
        ];
        for (old, new) in cases {
            let expected = (!new.is_empty()).then(|| new.to_owned());
            assert_eq!(rewrite(old, &names), expected, "{old}");
        }
    }

    struct Put(Vec<(&'static str, Value)>);

    impl Action for Put {
        fn name(&self) -> &'static str {
            "test.put"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            for (kind, row) in &self.0 {
                match *kind {
                    "task" => tx.put(&TaskRow(row.clone())),
                    "task_entry" => tx.put(&EntryRow(row.clone())),
                    _ => tx.put(&ReviewRow(row.clone())),
                }
            }
            Ok(())
        }
    }

    fn task(id: &str, purpose: &str, remote: bool) -> (&'static str, Value) {
        let mut task = json!({
            "id": id, "title": format!("Ticket {id}"), "purpose": purpose,
            "created_by": {"type": "operator"}, "created": 1, "updated": 2,
        });
        if remote {
            task["remote"] = json!({"host": "linear", "connection": "work", "key": "WW-1"});
        }
        ("task", task)
    }

    fn comment(task: &str, n: u64) -> (&'static str, Value) {
        let change = json!({"type": "comment", "text": "Waits on CR-1"});
        ("task_entry", json!({"task": task, "n": n, "at": 5, "actor": {"type": "operator"}, "change": change}))
    }

    fn review(id: &str, remote: bool) -> (&'static str, Value) {
        let mut review = json!({
            "id": id, "title": "Login fix", "on": {"type": "ticket", "ticket": "t1"}, "status": "open",
            "created_by": {"type": "operator"}, "created": 1, "updated": 2,
            "request": {
                "summary": "Follows CR-1",
                "threads": [{"id": 1, "path": "a.rs", "comments": [
                    {"by": {"type": "operator"}, "at": 3, "text": "See agent-hub://review/CR-1"}
                ]}],
            }
        });
        if remote {
            review["remote"] = json!({"host": "github", "connection": "gh", "key": "app#4"});
        }
        ("review", review)
    }

    #[test]
    fn renames_what_is_local_once_and_leaves_what_lives_on_a_host() {
        let hub = Hub::in_memory().unwrap();
        let rows = vec![
            task("t1", "After CR-1", false),
            task("t2", "After CR-1", true),
            comment("t1", 1),
            comment("t2", 1),
            review("r1", false),
            review("q1", true),
        ];
        hub.apply(&Actor::App, &Put(rows)).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 3);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0, "once");

        let tasks = hub.read(ar_tasks::data::load).unwrap();
        let purpose = |id| tasks.get(ar_tasks::TaskId(id)).unwrap().purpose.clone();
        assert_eq!((purpose(1), purpose(2)), ("After PR-1".into(), "After CR-1".into()));
        let comment_of = |id| {
            let history = hub.read(|read| ar_tasks::data::history(read, ar_tasks::TaskId(id))).unwrap();
            history.into_iter().find_map(|entry| match entry.change {
                ar_tasks::history::Change::Comment { text, .. } => Some(text),
                _ => None,
            })
        };
        assert_eq!(comment_of(1).as_deref(), Some("Waits on PR-1"));
        assert_eq!(comment_of(2).as_deref(), Some("Waits on CR-1"));
        let local = &tasks.review(PullRequestId(1)).unwrap().request;
        assert_eq!(local.summary, "Follows PR-1");
        assert_eq!(local.threads[0].comments[0].text, "See agent-hub://pull-request/PR-1");
        let theirs = &tasks.review(PullRequestId::hosted(1)).unwrap().request;
        assert_eq!(theirs.summary, "Follows CR-1");
    }
}
