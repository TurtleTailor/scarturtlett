# Playbook: one triage round

For a maintainer's AI agent. Input: the repository, <owner/name>.

Do one triage round as `docs/triage.md` describes. You need `gh` signed in as a maintainer; without it, say so and stop.

1. List the open issues labelled `report` and `status: needs triage`, oldest first, and the open and recently closed `defect` issues with their "Affected hardware" tables.
2. For each report, decide and show the person a table before changing anything: report number, card and VRAM, result, and the action (needs info / consolidate into #N / new defect / clean run / regression of #N), with the log evidence that made you match it. Match by evidence in the log, not by the tester's title.
3. Flag any report that holds game files, a link to the game or personal data. Those are handled first, by the person.
4. After the person approves the table, apply it: hardware labels, the new row in the defect's table, the "Consolidated into #N" comment, close as duplicate; open new defects with the Defect form's sections; `priority: memory` on anything about running out of RAM or VRAM, `priority: crash` on crashes.
5. List the defects that now have enough to be `status: ready` (symptom, reproduction, evidence, suspected area, what done looks like) and propose the missing parts for the others.
6. List `status: claimed` issues older than 7 days without a pull request and `status: fixed-unverified` issues older than 14 days.
7. Regenerate the digest (`scripts/issue-digest.ps1 -Repo <owner/name>`) and show the diff for the person to commit.

Never close, label or comment without the person having approved that batch.
