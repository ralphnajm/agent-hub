# GitHub response fixtures

The pull fixtures preserve the REST list and GraphQL response shapes, with
fixture-only identities, repository names, timestamps and commit IDs. The UI
fixture substitutes commits from its private git remote for the placeholder
object IDs. The fake curl program supplies HTTP headers for conditional GETs.

`push_find_pull_*.json` and `push_create_pull*.json` were written by hand from
GitHub's GraphQL schema (`Repository.pullRequests`, `createPullRequest`), not
recorded: making a pull request there to record one isn't something a test may do.
