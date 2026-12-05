# Triage and maintenance

How reports become defects, how defects become fixes, and how the state of it
all stays readable by a person or an AI agent in one page. For maintainers; the
playbook `docs/agents/triage.md` follows this page.

## The three kinds of issue

| Kind | Label | Who opens it | What it is |
|---|---|---|---|
| Test report | `report` | testers | What happened in one session on one machine. Raw data. Never fixed, only consolidated. |
| Defect | `defect` | triage, contributors | One problem, described once, with every machine that shows it and its fix. |
| Task | `task` | maintainers, contributors | Work that is not a defect: a memory reduction, a port, tooling, documents. |

The rule that keeps dozens of reports manageable: **one defect per problem, and
every fact about that problem in the defect**. Reports point to it; pull
requests close it; testers verify on it.

## Consolidating a report

For each open `report` with `status: needs triage`:

1. **Check it is usable.** Commit, card, VRAM, driver, command line and the
   pasted `scarturtlett-report.md` are there; the caches were prepared. If not,
   ask once, set `status: needs info`. No answer in 14 days: close.
2. **Check it for what must not be there.** Game files, links to the game,
   personal data. Delete the content first, then go on.
3. **Label the hardware**: `gpu: <vendor>` and `vram: <size>` from the form.
4. **Find its defect.** Match by symptom and by the evidence in the log (the
   error text, the failing call, the crash address), not by the title the
   tester wrote. Search open and closed defects.
   - **Matches an open defect:** add a row to its "Affected hardware" table
     (card, VRAM, driver, commit, report number), add the `gpu:` and `vram:`
     labels to the defect, comment on the report "Consolidated into #N" and
     close it as `duplicate`.
   - **Matches a closed, verified defect** and the report's commit is newer
     than the fix: a regression. Open a new defect that names the old one.
   - **Matches nothing:** open a **Defect** from the form, copy the evidence
     (short excerpts, not the whole log), start its hardware table with this
     machine, then close the report the same way.
   - **Ran without problems:** label the hardware and close as completed. If
     an open defect was expected on that kind of card, add the machine to that
     defect's "Not affected" table: it is what narrows a cause.
5. **A report with several problems** is split: one defect each.

A defect's status then moves on:

| Label | Meaning | Who moves it |
|---|---|---|
| `status: needs triage` | new, unread | - |
| `status: needs info` | waiting for the reporter | maintainer |
| `status: confirmed` | reproduced, or reported by two machines; cause unknown | maintainer |
| `status: ready` | scoped well enough to hand to a contributor or an agent | maintainer |
| `status: claimed` | assigned after a `/claim` comment | maintainer |
| `status: fixed-unverified` | fix is on `main`; "Fix" section filled | maintainer, at merge |
| `status: verified` | a tester with affected hardware confirmed; closed | maintainer |

An issue is `status: ready` when someone who has never seen it can start: the
symptom, how to reproduce it, the evidence, the suspected area, and what "done"
looks like. That is also what an AI agent needs, so writing it well is most of
the work of delegating.

## Priority

`priority: memory` goes on every issue that reduces RAM or VRAM use or reports
running out of either: it is the project's main goal and is reviewed and merged
first. `priority: crash` is next. Everything else is unlabelled and waits its
turn.

## Hardware labels

`gpu: nvidia | amd | intel` and `vram: 4gb | 6gb | 8gb | 12gb | 16gb+` say where
a defect **was seen**, not where it is limited to. A defect seen on several
cards carries several. They are what lets a contributor ask "what is broken on
AMD with 8 GB" and a tester ask "what should I verify on my card".

`area: *` labels say which crate holds the cause, once known.
`.github/labels.json` has the full list; `scripts/github-labels.ps1` creates
them.

## At merge

1. CI is green; the pull request template is filled, the "AI use" and "Tested
   on" sections included; the review (`docs/agents/review-pr.md`) is clean.
2. Squash-merge. The squash message keeps the `Co-Authored-By` trailers.
3. On the issue: fill the "Fix" section (pull request, commit on `main`), set
   `status: fixed-unverified`, and comment for the testers of the affected
   hardware with the commit to test and whether the caches must be made again.
   Reopen the issue if the merge closed it: it closes when it is verified.
4. Other open pull requests that touch the same files get `needs rebase`.

Merge order when several are ready: `priority: memory`, `priority: crash`, then
oldest first. Pull requests that edit the same function are merged one at a
time, the others rebased in between.

## The digest

`docs/status/issues.md` is the whole state in one page: ready, claimed, fixed
and waiting for a tester, verified, closed, and the hardware of the reports. It
is generated, never edited:

```powershell
scripts\issue-digest.ps1 -Repo <owner/name>
```

Regenerate and commit it after each triage round and each batch of merges
(`docs(status): digest of <date>`). It is what an agent without GitHub access
reads first, and what a returning contributor reads to see what was fixed.

## Stale work

- A claim with no pull request after 7 days: comment, unassign, back to
  `status: ready`.
- A pull request with `needs rebase` or unanswered review for 14 days: close
  with a note; the branch can be reopened.
- `status: fixed-unverified` for 14 days with no tester answer: close as
  verified by the pull request's own evidence, and say so in the closing
  comment.

## Repository settings (once)

- Default branch `main`, protected: pull request required, the `check` job of
  CI required, no force push. Squash merge only.
- Actions: require approval for workflows of first-time contributors; workflow
  permissions read-only.
- Issues: blank issues are off (`.github/ISSUE_TEMPLATE/config.yml`).
- Labels: `scripts\github-labels.ps1 -Repo <owner/name> -Apply`.
- Do not enable Discussions or a wiki until someone moderates them: requests
  for the game land there first.
- Delete, do not answer, any post that links to the game or asks where to get
  it.
