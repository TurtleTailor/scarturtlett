# Playbook: work one issue

For an AI agent, or a person. Input: the issue number, written #N below.

Work issue #N of this repository. Follow `AGENTS.md` and `CONTRIBUTING.md`; this is the order.

1. **Read the state.** `docs/status/issues.md`, then the issue and all its comments (with `gh issue view N --comments` if `gh` is available; otherwise ask the person to paste it). Stop and tell the person if the issue is not `status: ready` or assigned to them, or if it is already fixed.
2. **Check overlap.** List the open pull requests and the files they touch (`gh pr list`, `gh pr diff --name-only`). If one covers this issue or edits the function you need, stop and report it.
3. **Check history.** Search `docs/ports.md` and `docs/perf/log/` for the same idea. Say what was already tried and with what verdict.
4. **Say your plan in a few lines** before editing: the cause as far as it is observed, what is still a hypothesis, the test you will write, the files you will touch.
5. **Branch from the newest `main`**: `git switch -c issue-N-<short-name> origin/main`.
6. **Test first**, then the smallest change. Never format the Slim-origin crates. New behaviour that is not better on every card goes behind a documented `VICTORY_*` switch, off by default.
7. **Memory or performance claim:** measure with `scarturtlett-bench` as `docs/perf/method.md` says and write `docs/perf/log/<date>-<change>.md`. Without the game or the card, claim nothing and ask for a tester in the pull request text.
8. **Run the checks** and show their output: `cargo fmt --all -- --check`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask policy`.
9. **Commit** as `type(area): what changed`, with why in the body.
10. **Write the pull request text** from `.github/PULL_REQUEST_TEMPLATE.md`, every section filled honestly ("not run in the title" where true; the "AI use" section names you). Show it to the person. Do not push or open anything until they say so.
