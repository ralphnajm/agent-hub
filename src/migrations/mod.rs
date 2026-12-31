//! The app's data migrations ([`ar_data::data_migrations`]): small scripts
//! that convert data kept in an older shape into the current one, so the
//! rest of the app only knows the current shape. One file per script, named
//! for the day it was added and what it converts; [`SCRIPTS`] lists them in
//! the order they run. Every one runs at every start, after the imports of
//! the files from before the data layer and before anything reads the data.
//!
//! Changing how something is stored is adding a script here that finds the
//! rows still in the old shape (one indexed query or a cheap scan, so a start
//! with nothing to convert stays fast) and converts only those, in a
//! transaction, through [`Run::apply`](ar_data::data_migrations::Run::apply).
//! Scripts stay: nothing records that one ran.

use ar_data::Hub;
use ar_data::data_migrations::{self, Script};

#[path = "2026_12_29_all_work_on_hub.rs"]
mod all_work_on_hub;
#[path = "2026_12_22_automation_events_with_filters.rs"]
mod automation_events_with_filters;
#[path = "2026_12_14_bot_assignees_by_id.rs"]
mod bot_assignees_by_id;
#[path = "2026_12_22_bot_threads_without_the_operator.rs"]
mod bot_threads_without_the_operator;
#[path = "2026_12_08_bots_without_access.rs"]
mod bots_without_access;
#[path = "2026_12_27_close_cancelled_pull_requests.rs"]
mod close_cancelled_pull_requests;
#[path = "2026_12_14_done_ticket_plans_archived.rs"]
mod done_ticket_plans_archived;
#[path = "2026_12_09_drop_done_fold.rs"]
mod drop_done_fold;
#[path = "2026_12_09_general_comments_as_comments.rs"]
mod general_comments_as_comments;
#[path = "2026_12_29_git_authors_by_email.rs"]
mod git_authors_by_email;
#[path = "2026_12_15_github_repo_sync_per_repo.rs"]
mod github_repo_sync_per_repo;
#[path = "2026_12_28_history_of_files_only.rs"]
mod history_of_files_only;
#[path = "2026_12_29_inbox_from_what_waits.rs"]
mod inbox_from_what_waits;
#[path = "2026_12_31_inbox_without_blocked_moves.rs"]
mod inbox_without_blocked_moves;
#[path = "2026_12_09_interrupted_usage_pauses.rs"]
mod interrupted_usage_pauses;
#[path = "2026_12_14_linear_local_status_choices.rs"]
mod linear_local_status_choices;
#[path = "2026_12_14_linear_planning_state.rs"]
mod linear_planning_state;
#[path = "2026_12_29_linear_triage_states.rs"]
mod linear_triage_states;
#[path = "2026_12_10_mcp_servers_everywhere.rs"]
mod mcp_servers_everywhere;
#[path = "2026_12_14_mcp_sign_in_by_the_app.rs"]
mod mcp_sign_in_by_the_app;
#[path = "2026_12_27_open_approved_pull_requests.rs"]
mod open_approved_pull_requests;
#[path = "2026_12_29_paths_opened.rs"]
mod paths_opened;
#[path = "2026_12_29_people_joined.rs"]
mod people_joined;
#[path = "2026_12_29_person_accounts_as_lists.rs"]
mod person_accounts_as_lists;
#[path = "2026_12_11_person_external_as_accounts.rs"]
mod person_external_as_accounts;
#[path = "2026_12_11_plans_as_documents.rs"]
mod plans_as_documents;
#[path = "2026_12_30_private_comments.rs"]
mod private_comments;
#[path = "2026_12_11_project_as_repo.rs"]
mod project_as_repo;
#[path = "2026_12_11_project_history_as_repo.rs"]
mod project_history_as_repo;
#[path = "2026_12_22_projects_rail_into_tickets.rs"]
mod projects_rail_into_tickets;
#[path = "2026_12_23_pull_request_events.rs"]
mod pull_request_events;
#[path = "2026_12_23_pull_request_keys.rs"]
mod pull_request_keys;
#[path = "2026_12_28_pull_request_reviewer_answers.rs"]
mod pull_request_reviewer_answers;
#[path = "2026_12_08_queued_usage_limit_notices.rs"]
mod queued_usage_limit_notices;
#[path = "2026_12_11_repo_storage_names.rs"]
mod repo_storage_names;
#[path = "2026_12_29_repo_views_without_branches.rs"]
mod repo_views_without_branches;
#[path = "2026_12_10_review_pins_and_claims_numbered.rs"]
mod review_pins_and_claims_numbered;
#[path = "2026_12_09_review_request_versions.rs"]
mod review_request_versions;
#[path = "2026_12_22_review_waiting_row.rs"]
mod review_waiting_row;
#[path = "2026_12_08_reviews_as_branch_pairs.rs"]
mod reviews_as_branch_pairs;
#[path = "2026_12_08_reviews_as_their_own_entities.rs"]
mod reviews_as_their_own_entities;
#[path = "2026_12_08_reviews_have_reviewers.rs"]
mod reviews_have_reviewers;
#[path = "2026_12_09_reviews_merge_into_local_branches.rs"]
mod reviews_merge_into_local_branches;
#[path = "2026_12_14_reviews_without_filters.rs"]
mod reviews_without_filters;
#[path = "2026_12_09_routing_without_kinds.rs"]
mod routing_without_kinds;
#[path = "2026_12_14_settings_tab_without_repos.rs"]
mod settings_tab_without_repos;
#[path = "2026_12_22_sidebar_without_bot_threads.rs"]
mod sidebar_without_bot_threads;
#[path = "2026_12_04_split_task_assignments.rs"]
mod split_task_assignments;
#[path = "2026_12_11_task_external_as_remote.rs"]
mod task_external_as_remote;
#[path = "2026_12_10_tasks_use_default_agent.rs"]
mod tasks_use_default_agent;
#[path = "2026_12_10_tasks_without_handover.rs"]
mod tasks_without_handover;
#[path = "2026_12_04_thread_participants.rs"]
mod thread_participants;
#[path = "2026_12_29_threads_moved.rs"]
mod threads_moved;
#[path = "2026_12_08_threads_without_review_state.rs"]
mod threads_without_review_state;
#[path = "2026_12_10_ticket_and_review_keys.rs"]
mod ticket_and_review_keys;
#[path = "2026_12_11_ticket_document_links.rs"]
mod ticket_document_links;
#[path = "2026_12_14_ticket_views_as_tabs.rs"]
mod ticket_views_as_tabs;
#[path = "2026_12_08_tickets_have_people.rs"]
mod tickets_have_people;
#[path = "2026_12_09_update_summaries_as_comments.rs"]
mod update_summaries_as_comments;

#[path = "2026_12_31_unread_chats_in_the_inbox.rs"]
mod unread_chats_in_the_inbox;

#[path = "2026_12_28_usage_by_provider.rs"]
mod usage_by_provider;

#[path = "2026_12_09_blocked_tasks_to_do.rs"]
mod blocked_tasks_to_do;

/// Every script, in dependency order.
pub const SCRIPTS: &[Script] = &[
    // First: it reads and writes raw rows only, and every script after it, typed or raw, finds a
    // repo folder as `repo`. None of them writes a `project` back: the legacy review rows they
    // read (`legacy_reviews`) read either name.
    project_as_repo::SCRIPT,
    repo_storage_names::SCRIPT,
    // Raw history rows only: what a ticket's repo changes were called when the repo was `project`.
    project_history_as_repo::SCRIPT,
    // Raw rows only, and before anything reads a `Person` typed: first their ids on other trackers as
    // accounts, then the accounts as lists.
    person_external_as_accounts::SCRIPT,
    person_accounts_as_lists::SCRIPT,
    // Raw rows, which nothing else here reads but `repo_storage_names`, before it.
    git_authors_by_email::SCRIPT,
    // Normalize old states before scripts that read typed threads, tasks and
    // history: those fail on a state the app no longer knows. Both scripts
    // read raw rows only, so they need nothing before them.
    // Raw rows only, and before every script that loads the tasks typed, which read a plan as its
    // ticket keeps it now.
    plans_as_documents::SCRIPT,
    close_cancelled_pull_requests::SCRIPT,
    threads_without_review_state::SCRIPT,
    blocked_tasks_to_do::SCRIPT,
    interrupted_usage_pauses::SCRIPT,
    // Raw rows too: typed history fails on the kinds of work's entries.
    routing_without_kinds::SCRIPT,
    tasks_without_handover::SCRIPT,
    split_task_assignments::SCRIPT,
    thread_participants::SCRIPT,
    tickets_have_people::SCRIPT,
    reviews_as_their_own_entities::SCRIPT,
    // Reads typed tasks, so after the scripts that bring them to their current shape. Scripts
    // are recorded by name, so moving this one re-runs nothing where it already ran.
    tasks_use_default_agent::SCRIPT,
    // Before anything rewrites a review whole, so none loses its reviewer.
    reviews_have_reviewers::SCRIPT,
    // Before the legacy pins, so it doesn't take a review waiting on its pin for an old one.
    review_pins_and_claims_numbered::SCRIPT,
    reviews_as_branch_pairs::SCRIPT,
    reviews_merge_into_local_branches::SCRIPT,
    bots_without_access::SCRIPT,
    queued_usage_limit_notices::SCRIPT,
    drop_done_fold::SCRIPT,
    general_comments_as_comments::SCRIPT,
    update_summaries_as_comments::SCRIPT,
    review_request_versions::SCRIPT,
    mcp_servers_everywhere::SCRIPT,
    // After every script that changes reviews' shape or text.
    ticket_and_review_keys::SCRIPT,
    ticket_document_links::SCRIPT,
    // Raw rows: a ticket's link to a tracker, in the shape the domain code reads.
    task_external_as_remote::SCRIPT,
    projects_rail_into_tickets::SCRIPT,
    // Raw UI state: before anything reads it typed, which fails on a bot unfolded in the sidebar.
    sidebar_without_bot_threads::SCRIPT,
    linear_local_status_choices::SCRIPT,
    // Last: reads plan records and tickets as stored now.
    done_ticket_plans_archived::SCRIPT,
    // Raw UI state: after the script that renamed the `projects` tab to `repos`.
    settings_tab_without_repos::SCRIPT,
    // Raw UI state too.
    reviews_without_filters::SCRIPT,
    // Raw UI state: the Tasks sidebar's quick filters, as the views shown as tabs.
    ticket_views_as_tabs::SCRIPT,
    // Tickets assigned to a bot by its name: after the scripts that give tickets their assignees and threads their participants.
    bot_assignees_by_id::SCRIPT,
    // Reads connections and tickets as stored now: after the scripts that bring tickets to their current shape.
    linear_planning_state::SCRIPT,
    // The same: which state a ticket is in there, by its type.
    linear_triage_states::SCRIPT,
    // Raw connection rows: the repos switched off on GitHub become each repo's own setting.
    github_repo_sync_per_repo::SCRIPT,
    // Last: the agents' sign-ins and MCP status mean nothing to the app's own (`crate::mcp_probe`).
    mcp_sign_in_by_the_app::SCRIPT,
    // Raw automation rows: after the script that moves their folders from `project` to `repo`.
    automation_events_with_filters::SCRIPT,
    review_waiting_row::SCRIPT,
    // After the scripts that give threads their participants, and tickets their bots' ids.
    bot_threads_without_the_operator::SCRIPT,
    // Raw rows, after every script that changes reviews' shape or text, and `task_external_as_remote`:
    // it tells what lives on a host by its `remote`.
    pull_request_keys::SCRIPT,
    // Raw automation rows: after the script that gives them events with filters.
    pull_request_events::SCRIPT,
    open_approved_pull_requests::SCRIPT,
    pull_request_reviewer_answers::SCRIPT,
    // Raw usage rows, which nothing else here reads.
    usage_by_provider::SCRIPT,
    // Raw rows: a history without a path no longer reads typed.
    history_of_files_only::SCRIPT,
    // Raw thread rows, which every script before reads without it.
    threads_moved::SCRIPT,
    // Raw UI state.
    repo_views_without_branches::SCRIPT,
    // Raw UI state too: after the scripts that name repos and projects as they're named now.
    paths_opened::SCRIPT,
    // Raw rows: bots, tickets, settings and views in their current shape.
    all_work_on_hub::SCRIPT,
    // Reads tickets, plans and pull requests as stored now.
    inbox_from_what_waits::SCRIPT,
    // After them all: it reads people and commits' authors typed, and rewrites whatever names a person,
    // typed too, when it finds two who are one.
    people_joined::SCRIPT,
    // Typed comments and pull requests, after every script that changes either.
    private_comments::SCRIPT,
    // Reads threads, tickets and entries as stored now, and a raw row of the UI state.
    unread_chats_in_the_inbox::SCRIPT,
    // Entries as stored now.
    inbox_without_blocked_moves::SCRIPT,
];

/// Runs every script on `hub`, logging what each converted or why it failed; whether none did.
pub fn run(hub: &Hub) -> bool {
    data_migrations::run(hub, SCRIPTS).outcomes.iter().all(|(_, outcome)| outcome.is_ok())
}

/// Runs `script` alone on `hub`: how many rows it converted.
#[cfg(test)]
fn run_one(hub: &Hub, script: Script) -> usize {
    let report = data_migrations::run(hub, &[script]);
    match report.outcomes.into_iter().next() {
        Some((_, Ok(converted))) => converted,
        Some((name, Err(err))) => panic!("{name} failed: {err}"),
        None => unreachable!("one script ran"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_script_is_its_own_file_named_for_the_day_it_was_added() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations");
        let names: Vec<&str> = SCRIPTS.iter().map(|script| script.name).collect();
        for name in names {
            assert!(dir.join(format!("{name}.rs")).is_file(), "{name} is src/migrations/{name}.rs");
            let date = name.get(..10).unwrap_or_default();
            assert!(jiff::civil::Date::strptime("%Y_%m_%d", date).is_ok(), "{name} starts with its date");
        }
    }

    #[test]
    fn the_default_agent_script_runs_after_those_that_shape_typed_tasks() {
        let at = |script: Script| SCRIPTS.iter().position(|other| other.name == script.name).unwrap();
        let default_agent = at(tasks_use_default_agent::SCRIPT);
        assert!(default_agent > at(tickets_have_people::SCRIPT));
        assert!(default_agent > at(reviews_as_their_own_entities::SCRIPT));
    }

    /// The whole chain on a database from before the scripts: every one runs,
    /// and a second start finds nothing to do.
    #[test]
    fn every_script_runs_on_an_old_database_and_once() {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&ar_data::Actor::App, &threads_without_review_state::tests::OldThreads).unwrap();
        let report = data_migrations::run(&hub, SCRIPTS);
        for (name, outcome) in &report.outcomes {
            assert!(outcome.is_ok(), "{name} failed: {outcome:?}");
        }
        let threads = hub.read(ar_store::thread_data::all).unwrap();
        assert!(threads.iter().all(|thread| !thread.meta.participants.is_empty()), "every thread has participants");
        let again = data_migrations::run(&hub, SCRIPTS);
        let converted: Vec<_> =
            again.outcomes.iter().map(|(name, outcome)| (*name, outcome.as_ref().ok().copied())).collect();
        assert!(converted.iter().all(|(_, outcome)| *outcome == Some(0)), "once: {converted:?}");
    }

    /// What each person is called and whether they're active or an app, by id, with how many there
    /// are and their accounts on each host printed. Raw, as the rows may be from before.
    #[expect(clippy::print_stdout, reason = "part of the dry run")]
    fn people_of(hub: &Hub) -> std::collections::BTreeMap<String, (String, bool, bool)> {
        let people = hub.read(|read| read.filter::<person_accounts_as_lists::RawPerson>("1 = 1", &[])).unwrap();
        let on = |host: &str| -> usize {
            people
                .iter()
                .map(|person| &person.0["accounts"][host])
                .map(|a| a.as_array().map_or(usize::from(a.is_object()), Vec::len))
                .sum()
        };
        let apps = people.iter().filter(|person| person.0["app"] == true).count();
        println!(
            "  {} people, {} accounts on Linear, {} on GitHub, {apps} apps",
            people.len(),
            on("linear"),
            on("github")
        );
        let of = |person: &serde_json::Value| {
            (person["name"].as_str().unwrap_or_default().to_owned(), person["active"] != false, person["app"] == true)
        };
        people.iter().map(|person| (person.0["id"].as_str().unwrap_or_default().to_owned(), of(&person.0))).collect()
    }

    /// The people each row names, by its kind and id.
    type References = std::collections::BTreeMap<(String, String), Vec<String>>;

    /// How often each person is named in each kind, whatever kinds there are, printed with what waits to be
    /// sent; and whom each row names, to tell which changed.
    #[expect(clippy::print_stdout, reason = "part of the dry run")]
    fn references(hub: &Hub) -> References {
        fn named(value: &serde_json::Value, found: &mut Vec<String>) {
            match value {
                serde_json::Value::Object(fields) => {
                    match (
                        fields.get("type").and_then(|kind| kind.as_str()),
                        fields.get("id").and_then(|id| id.as_str()),
                    ) {
                        (Some("person"), Some(id)) => return found.push(id.to_owned()),
                        // How an actor who's the operator is written.
                        (Some("operator"), None) => return found.push(ar_tasks::OPERATOR.to_owned()),
                        _ => {}
                    }
                    fields.values().for_each(|value| named(value, found));
                }
                serde_json::Value::Array(items) => items.iter().for_each(|value| named(value, found)),
                serde_json::Value::String(text) => {
                    found.extend(
                        ["person:", "watcher:"]
                            .iter()
                            .filter_map(|prefix| text.strip_prefix(prefix))
                            .map(str::to_owned),
                    );
                }
                _ => {}
            }
        }
        use std::collections::BTreeMap;
        let (rows, unsent) = hub
            .read(|read| {
                let mut rows = BTreeMap::new();
                for kind in data_migrations::EntityRow::kinds(read)?.into_iter().filter(|kind| kind != "person_join") {
                    for row in data_migrations::EntityRow::matching(read, &kind, "1", &[])? {
                        let mut found = Vec::new();
                        named(&row.body, &mut found);
                        rows.insert((kind.clone(), row.id), found);
                    }
                }
                let unsent = ["linear", "github", "git", "review-delivery"]
                    .map(|name| read.unsent(name).map(|all| (name, all.len())));
                Ok((rows, unsent.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?))
            })
            .unwrap();
        let (mut kinds, mut people) = (BTreeMap::<&str, usize>::new(), BTreeMap::<&str, usize>::new());
        for ((kind, _), found) in &rows {
            *kinds.entry(kind).or_default() += found.len();
            for id in found {
                *people.entry(id).or_default() += 1;
            }
        }
        kinds.retain(|_, count| *count > 0);
        println!("  references by kind, {} in all: {kinds:?}", kinds.values().sum::<usize>());
        println!("  references by person: {people:?}");
        println!("  unsent effects: {unsent:?}");
        rows
    }

    /// Prints who joined whom and by what, and how many rows of each kind name other people than `before`.
    #[expect(clippy::print_stdout, reason = "part of the dry run")]
    fn print_joins(hub: &Hub, before: &References) -> References {
        use ar_tasks::people::join::{PersonJoin, pending};
        for join in hub.read(|read| read.filter::<PersonJoin>("", &[])).unwrap() {
            println!("  joined: {} is {}, by {:?}: {}", join.former.id, join.kept, join.rule, join.by);
        }
        for person in hub.read(ar_tasks::people::all).unwrap() {
            let given = |email: &&String| !person.accounts.values().flatten().any(|a| a.email.as_ref() == Some(email));
            for email in person.emails.iter().filter(given) {
                println!("  address no account of theirs gives: {email} is {}'s", person.id);
            }
        }
        let found = hub.read(pending).unwrap();
        for refused in &found.refused {
            println!(
                "  not joined: {}, by {:?} {}: {}",
                refused.people.join(" and "),
                refused.rule,
                refused.by,
                refused.why
            );
        }
        let mut changed = std::collections::BTreeMap::<&str, usize>::new();
        let after = references(hub);
        for ((kind, _), _) in after.iter().filter(|(row, found)| before.get(row).is_some_and(|was| was != *found)) {
            *changed.entry(kind).or_default() += 1;
        }
        println!("  rows that name others than before: {changed:?}");
        after
    }

    /// Prints how many rows and addresses there are of commits' authors, by commit as before and by address.
    #[expect(clippy::print_stdout, reason = "part of the dry run")]
    fn count_authors(hub: &Hub) {
        let rows = hub.read(|read| data_migrations::EntityRow::matching(read, "author_profile", "1", &[])).unwrap();
        let of = |row: &data_migrations::EntityRow| row.body["profile"]["email"].as_str().map(str::to_lowercase);
        let addresses: std::collections::BTreeSet<_> = rows.iter().filter_map(of).collect();
        let authors = hub.read(ar_profiles::data::authors).unwrap();
        println!(
            "  authors by commit: {} rows, {} addresses, {} rows without one; by address: {} rows, {} with a GitHub account, {} with a picture",
            rows.len(),
            addresses.len(),
            rows.iter().filter(|row| of(row).is_none()).count(),
            authors.len(),
            authors.iter().filter(|author| author.github.is_some()).count(),
            authors.iter().filter(|author| author.picture.is_some()).count()
        );
    }

    /// Every script on a copy of a real database, saying what it held before
    /// and after: `AR_MIGRATE_DB=~/.local/share/agent-hub/hub.db cargo test
    /// --bin agent-hub dry_run -- --ignored --nocapture`. The database named
    /// is only read: its files are copied to a temporary folder first. With
    /// `AR_MIGRATE_REVIEWS=t71,t104`, those old ids must name reviews after.
    #[test]
    #[ignore = "needs a real database: AR_MIGRATE_DB=<hub.db>"]
    #[expect(clippy::print_stdout, reason = "a dry run reports its counts, run by hand with --nocapture")]
    fn dry_run_on_a_copy_of_a_real_database() {
        use ar_store::thread_data::StoredThread;
        use ar_tasks::legacy_reviews::{REVIEW_TASKS, ReviewRow, TASK_DRAFTS};
        use ar_tasks::reviews::ReviewDraft;
        use ar_tasks::{PullRequest, PullRequestRef};
        use bot_threads_without_the_operator::SHARED;

        const ONE_REVIEWER: &str = "json_type(body, '$.reviewers') IS NULL";
        const ON_A_BOT: &str = "json_extract(body, '$.reviewer.type') = 'bot' \
             OR json_extract(body, '$.reviewers[0].party.type') = 'bot'";
        let Some(source) = std::env::var_os("AR_MIGRATE_DB").map(std::path::PathBuf::from) else { return };
        let folder = tempfile::tempdir().unwrap();
        let copy = folder.path().join("hub.db");
        for suffix in ["", "-wal", "-shm"] {
            let from = std::path::PathBuf::from(format!("{}{suffix}", source.display()));
            if from.is_file() {
                std::fs::copy(&from, format!("{}{suffix}", copy.display())).unwrap();
            }
        }
        let hub = Hub::open(&copy).unwrap();
        let counts = |hub: &Hub| {
            hub.read(|read| {
                Ok([
                    ("task rows", read.count_where::<ReviewRow>("1 = 1", &[])?),
                    ("review task rows", read.count_where::<ReviewRow>(REVIEW_TASKS, &[])?),
                    ("reviews", read.count_where::<PullRequest>("1 = 1", &[])?),
                    ("drafts", read.count_where::<ReviewDraft>("1 = 1", &[])?),
                    ("drafts under task ids", read.count_where::<ReviewDraft>(TASK_DRAFTS, &[])?),
                    ("reviews with one reviewer", read.count_where::<PullRequest>(ONE_REVIEWER, &[])?),
                    ("reviews waiting on a bot", read.count_where::<PullRequest>(ON_A_BOT, &[])?),
                    ("threads of several", read.count_where::<StoredThread>(SHARED, &[])?),
                ])
            })
            .unwrap()
        };
        let general = |hub: &Hub| {
            hub.read(|read| {
                let reviews = read.filter::<PullRequest>(general_comments_as_comments::GENERAL_THREADS, &[])?;
                let summaries =
                    read.count_where::<PullRequest>(update_summaries_as_comments::UPDATES_WITH_SUMMARIES, &[])?;
                Ok((reviews.len(), general_comments_as_comments::comments_to_convert(&reviews), summaries))
            })
            .unwrap()
        };
        // Before the scripts run, an old database may not load typed yet: count none then.
        let comments = |hub: &Hub| {
            let Ok(tasks) = hub.read(ar_tasks::data::load) else { return 0 };
            let events = tasks.review_records().flat_map(|review| &review.request.timeline);
            events.filter(|event| matches!(event.what, ar_tasks::model::PullRequestChange::Comment { .. })).count()
        };
        println!("Before: {:?}", counts(&hub));
        let people = people_of(&hub);
        let named = references(&hub);
        count_authors(&hub);
        let (with_general, to_convert, summaries) = general(&hub);
        println!(
            "  general threads: {to_convert} to make comments, in {with_general} reviews with a thread on no file; \
             {summaries} reviews with an update that says something; {} comments",
            comments(&hub)
        );
        for row in hub.read(|read| read.filter::<ReviewRow>(REVIEW_TASKS, &[])).unwrap() {
            let row = &row.0;
            let (status, deleted, parent) = (&row["status"], &row["deleted"], &row["parent"]);
            println!("  review task {}: {status}, deleted {deleted}, on {parent}", row["id"]);
        }
        let report = data_migrations::run(&hub, SCRIPTS);
        for (name, outcome) in &report.outcomes {
            println!("{name}: {outcome:?}");
            assert!(outcome.is_ok(), "{name} failed");
        }
        let after = counts(&hub);
        println!("After: {after:?}");
        count_authors(&hub);
        for (id, now) in people_of(&hub) {
            let was = people.get(&id);
            if was.is_none_or(|was| was != &now) {
                println!("  {id}: {was:?} is now {now:?}");
            }
        }
        let after_first = print_joins(&hub, &named);
        for plan in hub.read(ar_data::usage::all).unwrap() {
            println!("  usage: {plan:?}");
        }
        let (with_general, to_convert, summaries) = general(&hub);
        println!(
            "  general threads: {to_convert} to make comments, in {with_general} reviews with a thread on no file; \
             {summaries} reviews with an update that says something; {} comments",
            comments(&hub)
        );
        assert_eq!((to_convert, summaries), (0, 0), "no general comment left as a thread, nor said in an update");
        assert_eq!((after[1].1, after[4].1, after[5].1), (0, 0, 0), "nothing left to convert");
        assert_eq!(after[7].1, 0, "each thread is one party's");
        let tasks = hub.read(ar_tasks::data::load).unwrap();
        for review in tasks.review_records() {
            let aliases: Vec<String> = review.request.aliases.iter().map(ToString::to_string).collect();
            println!(
                "{} {:?} on {:?}: {:?}, {:?}, waits on {:?}, also {}, {} threads, {} events",
                review.id,
                review.title,
                review.on,
                review.status,
                review.state(),
                review.reviewers.iter().map(|reviewer| &reviewer.party).collect::<Vec<_>>(),
                aliases.join(" "),
                review.request.threads.len(),
                review.request.timeline.len()
            );
        }
        for name in std::env::var("AR_MIGRATE_REVIEWS").unwrap_or_default().split(',').filter(|n| !n.is_empty()) {
            let named: PullRequestRef = name.trim().parse().unwrap();
            assert!(tasks.review_records().any(|review| review.is_named(named)), "{name} names a review");
        }
        for entry in hub.read(ar_tasks::inbox::load).unwrap().entries {
            println!(
                "inbox: {} {:?} at {} by {:?}: {:?}",
                entry.subject, entry.what, entry.at, entry.by, entry.excerpt
            );
        }
        // Once: a second start finds nothing to do.
        let again = data_migrations::run(&hub, SCRIPTS);
        let converted: Vec<_> =
            again.outcomes.iter().map(|(name, outcome)| (*name, outcome.as_ref().ok().copied())).collect();
        println!("Again: {converted:?}");
        people_of(&hub);
        assert_eq!(references(&hub), after_first, "a second start names nobody else");
        count_authors(&hub);
        assert!(converted.iter().all(|(name, outcome)| *outcome == Some(0) || name.contains("branch_pairs")));
    }
}
