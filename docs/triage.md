# Issue triage

A tracker stays useful when each open issue says what it's waiting for. Four state labels say it,
GitHub's own relationships replace "Blocked by #N" text, and a periodic pass closes what's done.
The labels live in [`.github/labels.tsv`](../.github/labels.tsv); `scripts/repo/labels.sh`
creates or updates them on a repository (never deleting one), and is safe to rerun.

## State labels

An issue with none of these is ready to work on: it has a why, steps and a done-when (the feature
form asks for all three).

| Label | Use when | Leaves when |
| --- | --- | --- |
| `needs-decision` | An owner's choice blocks it. Write the question, with the options, in the issue. | The owner answers in the issue. |
| `needs-evidence` | Nothing measured or reproduced yet. Say which is missing: a benchmark row, a failing command, a log. | The evidence is in the issue. |
| `needs-plan` | The goal is clear but there are no steps or no done-when. | Both are written. |
| `likely-done` | Code on main or a merged PR seems to do it. | Verified: closed with the evidence, or narrowed (below). |
| `blocked` | It waits on another issue (link it, below) or on an outside event, named in the issue. | The blocker closes or happens. |

Two more labels are read by workflows: `no-changelog` (the Changelog check passes a PR that
changes shipped code with nothing to tell users) and `breaking-change` (the CI semver job skips
its check for an intended break). `tracking` marks an epic.

## Relationships, not text

"Blocked by #12" in a body goes stale silently when #12 closes. GitHub's relationships show on
both issues, and a blocked issue shows when it is unblocked. Both APIs take the other issue's `id`
(`gh api repos/OWNER/REPO/issues/N --jq .id`), not its number:

```bash
# #34 is blocked by #12
gh api -X POST repos/OWNER/REPO/issues/34/dependencies/blocked_by -F issue_id="$(gh api repos/OWNER/REPO/issues/12 --jq .id)"
gh api repos/OWNER/REPO/issues/34/dependencies/blocked_by --jq '.[] | "#\(.number) \(.state) \(.title)"'

# #41 is part of the epic #11
gh api -X POST repos/OWNER/REPO/issues/11/sub_issues -F sub_issue_id="$(gh api repos/OWNER/REPO/issues/41 --jq .id)"
gh api repos/OWNER/REPO/issues/11/sub_issues --jq '.[] | "#\(.number) \(.state) \(.title)"'
```

## The triage pass

Now and then, and before planning a batch of work:

1. **`likely-done`:** check each against main and its done-when. Close it with the evidence (the
   PR, the commit, the command that shows it) or narrow it: edit the body to a "Remaining" list
   with its own done-when, and drop the label.
2. **Unlabeled issues:** give each a state label, or none if it's ready.
3. **`blocked`:** an issue whose blockers have all closed loses the label.
4. **`needs-decision`:** list the questions for the owner in one place, so they're answered
   together.
