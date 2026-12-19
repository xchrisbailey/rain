# Issue Tracker: GitHub

Issues and specs for Rain live in GitHub Issues for `xchrisbailey/rain`. Use the `gh` CLI for all operations.

## Conventions

- **Read an issue**: `gh issue view <n>` (or `gh issue view <n> --json number,title,body,labels,comments`).
- **List issues**: `gh issue list --state open --limit 50`.
- **Create an issue**: `gh issue create --title "..." --body "..."` (use `--parent <n>` and `--blocked-by <n>` when applicable).
- **Count open blockers**: `gh api repos/<owner>/<repo>/issues/<n> --jq .issue_dependencies_summary.blocked_by` (0 means unblocked).
- **Comment**: `gh issue comment <n> --body "..."`.
- **Close**: post the summary comment with `gh issue comment <n> --body "..."`, then run `gh issue close <n>`.
- **Labels**: `gh issue edit <n> --add-label "..."` / `--remove-label "..."`.

A ticket is unblocked when all of its `Blocked by` dependencies are closed.
