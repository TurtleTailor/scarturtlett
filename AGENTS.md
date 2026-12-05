# Rules for AI agents

You are working in scarturtlett, a Rust runtime that runs an Xbox Series
executable natively on Windows. **Its main goal is to use less RAM and less
VRAM.** Read this file at every start, then `CLAUDE.md` (commands, the map of
the crates) and `CONTRIBUTING.md` (the flow your person follows). Step-by-step
playbooks are in `docs/agents/`: `fix-issue.md`, `review-pr.md`, `triage.md`.

## Before you write code

1. Read `docs/status/issues.md`: what is known, claimed and already fixed. With
   network access, read the issue itself and its comments too.
2. Work on one issue that is `status: ready` or assigned to your person. No
   issue: draft one for your person to open, and stop.
3. Search the open pull requests for the files you will touch. If one already
   covers the problem or edits the same function, tell your person and stop.
4. Search `docs/ports.md` and `docs/perf/log/` for the idea. Many were already
   tried and measured, some refuted. Do not repeat a refuted experiment without
   a new reason.

## Hard rules

- Never read, list or open the folder that holds the game. Its path is only
  ever passed to a process as an argument. Documents say `<game dir>` and
  `<game exe>`.
- Never put in the repository, an issue or a pull request: game files or dumps,
  links to the game, text from the Microsoft GDK or GDKX, binaries, or personal
  data (user names in paths, machine names, e-mail addresses).
- No constants derived from the game (shader hashes, offsets, skipped passes)
  in new code.
- Never invent hardware, frame rates, memory figures or test results. If you
  did not run it, say "not run". If you ran it, give the command and the output.
- Keep observed apart from inferred. A cause you found by reading code is a
  hypothesis until a test or a log shows it.
- Nothing leaves the machine without your person's approval of that action: no
  push, no pull request, no issue, no comment, no close.
- Do not run another fork's launcher scripts: some scan disks, copy saves or
  clear caches.

## How to change the code

- Test first: a failing test, then the code.
- Smallest diff that does the job. No reformatting, no drive-by renames, no
  `Cargo.lock` change without a dependency change, no workflow changes.
- The Slim-origin crates (everything under `crates/` except
  `scarturtlett-metrics`, and `apps/scarturtlett`) are not formatted by
  rustfmt and keep their own lints. Never run a formatter over them; match the
  code around your change.
- A new behaviour that is not better on every card goes behind a `VICTORY_*`
  switch, off by default, documented where it is read and in
  `docs/switches.md`.
- A memory or performance claim needs a file in `docs/perf/log/` made with
  `scarturtlett-bench` (`docs/tools.md`, `docs/perf/method.md`). Without the
  game or the card, write the hypothesis, ask for a tester, and claim nothing.
- Code taken from another fork goes in `docs/ports.md` with its commit and
  licence, in the same commit.
- Before you say you are done, run and pass:
  `cargo fmt --all -- --check`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask policy`.

## What to hand to your person

A branch from the newest `main` with one issue's change, and the pull request
text following `.github/PULL_REQUEST_TEMPLATE.md`: the issue it closes, what
changes, the evidence, the hardware it ran on (or "not run in the title"), the
memory effect, and the "AI use" section naming you. Keep your `Co-Authored-By`
trailer on the commits.

## Reading and writing issues

- A **test report** is raw data from one session. A **defect** is one problem,
  tracked once, with a table of affected hardware. Fixes are tracked on
  defects. `docs/triage.md` has the formats and the labels.
- Do not open one issue per log line, or a second issue for a known symptom:
  add the new machine to the existing defect.
- Different cards fail differently. Do not generalise from one card to all:
  say which vendor, VRAM size and driver a statement holds for.
