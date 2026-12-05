<!-- One issue per pull request. Read CONTRIBUTING.md first. -->

Closes #

## What changes

<!-- Two or three sentences: what is different for a user or for the code, and why this way. -->

## Evidence

<!-- What you ran and what it showed. Tests added, commands and their output. -->

- [ ] `cargo fmt --all -- --check`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo xtask policy` pass here
- [ ] A test fails without this change and passes with it (or: why there is none)
- [ ] Memory or performance claim: a file in `docs/perf/log/` holds the measurement (or: no such claim)

## Tested on

<!-- "Not run in the title" is an honest answer and is better than a guess. -->

| GPU | VRAM | Driver | Ran the title? | Result |
|---|---|---|---|---|
|  |  |  |  |  |

## Memory

<!-- RAM and VRAM before and after, if this touches either. "No effect expected" if not. -->

## AI use

<!-- Which agent or model wrote or reviewed this, and what a person checked by hand. "None" if none. -->

## Other

- [ ] New switches are documented where they are read and listed in `docs/switches.md`
- [ ] Code taken from another project is in `docs/ports.md` or `PROVENANCE.md`, with commit and licence
- [ ] Nothing from the game, the GDK or the GDKX is in this change
