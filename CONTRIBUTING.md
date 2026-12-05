# Contributing

Thanks for helping. This project is written with AI agents and expects most
contributions to be made with one. The rules below are what lets one maintainer
merge dozens of them: every change is tied to an issue, small, checked by
machine, and honest about what was and was not tested.

Not a programmer? Test reports from your own PC are the most useful thing you
can give: see [`docs/testing.md`](docs/testing.md).

## What gets priority

**The main goal of the project is to use less RAM and less VRAM**, so that the
title runs on PCs with 6 GB of video memory or less and 16 GB of RAM. Work is
reviewed and merged in this order:

1. Changes that reduce RAM or VRAM use, with a measurement (`priority: memory`).
2. Crashes, freezes and failures to start (`priority: crash`).
3. Defects seen on hardware we do not own (AMD, Intel, small NVIDIA cards).
4. Everything else: visual options, features, refactors.

A change that makes something nicer at the cost of memory needs a switch that
is off by default, or it will be declined.

## The flow

```text
test report ──► defect or task ──► status: ready ──► /claim ──► pull request
                                                                    │
verified ◄── tester confirms ◄── status: fixed-unverified ◄── merge ┘
```

1. **Find or open the issue.** Every pull request closes exactly one issue.
   Read [`docs/status/issues.md`](docs/status/issues.md) (or the issue list)
   first: the problem may be known, claimed or already fixed. No issue yet?
   Open a **Defect** or a **Task** and wait for a maintainer to mark it
   `status: ready`. Typos and one-line document fixes need no issue.
2. **Claim it.** Comment `/claim` on a `status: ready` issue. The maintainer
   assigns it to you and sets `status: claimed`. A claim with no pull request
   after 7 days is released. Do not work on an issue someone else holds.
3. **Check for overlap.** Look at the open pull requests that touch the same
   files. Two very large files (`crates/scarturtlett-gpu/src/host.rs`,
   `crates/scarturtlett-shader/src/emit/lower.rs`) take most changes; if an
   open pull request already edits the function you need, say so on the issue
   and wait or coordinate.
4. **Branch from the newest `main`**, one branch per issue, never from another
   branch of yours. Keep the diff to the change: no reformatting, no renames in
   passing, no `Cargo.lock` changes without a dependency change, no workflow
   files.
5. **Work test-first** (below), run the checks, and open the pull request with
   the template filled in. Open it as a draft if you want early comments.
6. **Review.** CI must pass. The maintainer reviews (with an agent, using
   `docs/agents/review-pr.md`, which you can run yourself first). Answer
   review comments by changing the code or by explaining; do not ping.
7. **Merge.** Pull requests are squash-merged in priority order. If `main`
   moved under you and there is a conflict, you rebase (`needs rebase`).
8. **Verification.** The issue goes to `status: fixed-unverified` and stays
   open until a tester with affected hardware confirms. Only then is it closed
   as `status: verified`.

## Rules for every change

### Test first

Write a failing test, watch it fail for the right reason, then write the code
that makes it pass. A change that adds behaviour without a test will be asked
to add one, or to say why there cannot be one (a driver's behaviour on a card,
for example: then an `#[ignore]` test or a probe).

### Measure before you claim

Any statement about memory or performance (uses less VRAM, faster, fewer long
frames) needs a file in `docs/perf/log/` named `YYYY-MM-DD-<change>.md` with
the hypothesis, the exact commands, the result and a verdict. Compare paired
runs of the same route with a warm cache (`docs/perf/method.md`), and say "no
difference" when the difference is within the noise. A measurement that refutes
your idea is still worth committing: it stops the next person from trying it.

No game, or no card that shows the problem? Say so in the pull request and ask
for a tester on the issue. Never estimate a number.

### Say what you saw, and only that

- Never invent hardware, frame rates, memory figures or test results.
- Keep **observed** (a log line, a test, a measurement) apart from **inferred**
  (what the code looks like it does). A cause found only by reading code is a
  hypothesis: call it one.
- "Not run in the title" is an acceptable answer. A guess presented as a result
  is not, and gets the pull request closed.

### Switches

Every `VICTORY_*` switch is documented where it is read and listed in
`docs/switches.md`. A new behaviour that is not clearly better on every card
goes behind a switch, off by default, with a measurement saying when to turn
it on. No undocumented switches and no forgotten experiments.

### What may never be in the repository, an issue or a pull request

`cargo xtask policy` enforces part of this; you are responsible for all of it.

- Game files of any kind: executables, archives, assets, shader dumps, memory
  dumps, captures from frame debuggers, saves.
- Links to the game, or instructions for getting it.
- Text from the Microsoft GDK or GDKX documentation or headers, even short
  excerpts. Write what you learned in your own words.
- Constants derived from the game (shader hashes, offsets, lists of skipped
  passes) in new code. Title-specific data belongs in a profile the user keeps
  outside the repository. The Slim-origin tree holds some as a recorded debt
  (`PROVENANCE.md`): do not add to it.
- Binaries and build output (`.exe`, `.dll`, `.pdb`, archives).
- Personal data: user names in paths, machine names, e-mail addresses. Write
  `<game dir>`, `<game exe>` and `%LOCALAPPDATA%`.

### Imported code

Code from another project is recorded in the same commit that adds it: ports
from other forks in `docs/ports.md`, anything else in `PROVENANCE.md`, with the
repository, the exact commit and the licence. It must be compatible with
GPL-3.0-or-later, and the commit must be public.

The runtime crates (`crates/scarturtlett-*` except `scarturtlett-metrics`, and
`apps/scarturtlett`) come from VIctory-Slim_Shady. They are exempt from the
policy check, keep their own lint tables and are **not formatted by `cargo
fmt`**: a format pass on them is rejected, because it hides what a change did.

### Before you open a pull request

```powershell
cargo build --workspace
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask policy
```

### Style

- Everything in the repository is in English: code, comments, documents, file
  names, commit messages, issues and pull requests.
- Commit messages: `type(area): what changed` (`feat`, `fix`, `docs`, `test`,
  `refactor`, `perf`), then why, in plain sentences.
- Comments say what the code cannot: why, what was measured, what was tried.

## Working with an AI agent

Agents are welcome and need no permission. The rules for them are in
[`AGENTS.md`](AGENTS.md), which most agents read on their own; `CLAUDE.md`
adds the commands and the map of the code. What stays with you, the person:

- **You are the author.** You read the diff before it is pushed, you can
  explain it, and you answer the review. "The agent wrote it" is not an answer.
- **You approve what leaves your machine.** An agent does not push, open,
  comment on or close anything on GitHub without you agreeing to that action.
- **You disclose it.** Fill the "AI use" section of the pull request: which
  agent or model, and what you checked yourself (ran the tests, ran the title,
  on which card). Keep the `Co-Authored-By` trailer the agent adds.
- **One agent, one issue, one branch.** Do not let an agent open several pull
  requests for one problem or several issues for one log.

The repository ships playbooks that any agent can follow, in `docs/agents/`.
Tell your agent, for example, "follow `docs/agents/fix-issue.md` for issue 42":

| Playbook | What it does |
|---|---|
| `docs/agents/fix-issue.md` | Reads the issue and the digest, checks the claim and overlap, works test-first, runs the checks and drafts the pull request text for you to send. |
| `docs/agents/review-pr.md` | Reviews a pull request against these rules before the maintainer does. |
| `docs/agents/triage.md` | For maintainers: consolidates new test reports into defects. |

## Licence

By contributing you agree that your work is licensed under GPL-3.0-or-later.
