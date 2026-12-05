# Playbook: review a pull request

For an AI agent, or a person. Input: the pull request number, written #N below.

Review pull request #N. Read `CONTRIBUTING.md` and `AGENTS.md` first. Read the diff and the linked issue (`gh pr view N`, `gh pr diff N`), then answer each point with evidence from the diff, file and line.

**Scope**
- Closes exactly one issue, and the diff does only what that issue asks.
- No reformatting, no unrelated renames, no `Cargo.lock` or workflow changes without a reason. No formatting pass on Slim-origin crates.
- Overlap with other open pull requests on the same functions.

**Forbidden content** (any hit blocks the merge)
- Game files or dumps, links to the game, GDK or GDKX text, binaries, personal data (user names in paths, machine names, e-mail addresses).
- New constants derived from the game in code.

**Correctness**
- Read the changed code for bugs: lifetimes of host objects, unsafe blocks and their SAFETY comments, error paths, behaviour on cards other than the author's (vendor, VRAM size, features the probe reports).
- A test fails without the change and passes with it. Run `cargo test` for the touched crates if you have a checkout.

**Memory** (the project's main goal)
- Does this raise RAM or VRAM use on any path? If it adds a cache, a pool or a copy: how big, when freed, bounded by what.
- A memory or performance claim has a file in `docs/perf/log/` with commands and a verdict, and the numbers in the pull request match it.

**Honesty**
- "Tested on" and "AI use" are filled. Claims are marked observed or inferred. Nothing reads like an estimated measurement.

**Documents**
- New switches are documented where read and in `docs/switches.md`. Ported code is in `docs/ports.md` with commit and licence.

Finish with a verdict: **merge**, **merge after changes** (list them, most important first) or **decline** (why). Show the review to the person; post it only if they say so.
