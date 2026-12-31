# Linear fixtures

The answers the connector's tests and `scripts/fake-curl.sh` replay; the check-ui steps never
reach Linear. Ids, names and addresses are made up (`example`).

The project files (`project_*.json`, `projects_*.json`) were written by hand from Linear's public
schema (`schema.graphql`: `Project`, `ProjectUpdate`, `ProjectStatus`, `projectCreate`,
`projectUpdate`, `projectDelete`, `projectUnarchive`, `projectUpdateCreate`,
`projectUpdateUpdate`, `projectUpdateArchive`, `projectUpdateUnarchive`), not recorded: there
was no key to record them with. Replace them with recorded answers (personal data removed) when
one is at hand; the tests check the shapes the connector reads, so a recorded one that differs
shows up there.

Milestones and estimates are hand-written the same way (`project_milestones*.json`,
`milestone_ids.json`, the `estimate` and `projectMilestone` of the issue files and the team's
`issueEstimation*` fields in `viewer_and_teams.json`), from the schema's `ProjectMilestone`,
`Issue.estimate`, `Issue.projectMilestone`, `Team.issueEstimationType` and
`IssueUpdateInput.projectMilestoneId`.

Labels (`labels.json`, and the `labelIds` of the issue files) are hand-written the same way, from
the schema's `IssueLabel`, `Query.issueLabels`, `Issue.labelIds`,
`IssueUpdateInput.addedLabelIds` and `removedLabelIds`, and `IssueCreateInput.labelIds`.

Triage (`states_triage.json`, `issues_triage.json`) is hand-written the same way: the WW team with a
`triage` state before its others, three issues in it and one in its Backlog. `scripts/fake-curl.sh`
answers with them while `linear-stage` says `triage`.

Documents (`documents*.json`, `document_*.json`) are hand-written the same way, from the schema's
`Document`, `Query.documents`, `DocumentFilter.project`, `documentCreate`, `documentUpdate`,
`documentDelete` and `documentUnarchive`. The stand-in keeps what's sent to them
(`scripts/fake_linear_documents.py`) and answers with the text's bullets as `*`, as Linear writes them.

Replies (`issue_comments_replies.json`, `comments_replies.json`) are hand-written the same way, from the schema's
`Comment.parentId` and `CommentCreateInput.parentId`, which always name the first comment of a thread.
