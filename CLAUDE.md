# scarturtlett

Rust runtime that runs an Xbox Series executable natively on Windows (D3D12.X
to D3D12), with the measurement tooling that tells whether a change helped.
**Main goal: use less RAM and less VRAM**; work on that has priority.
GPL-3.0-or-later. Windows 11, NVIDIA first. `AGENTS.md` holds the rules every
agent follows and is read first.

The runtime is the VIctory-Slim_Shady code base, renamed (see `PROVENANCE.md`).
What is ours on top of it: the measurement library and tool, the repository
rules, the documents.

## Commands

```powershell
cargo build --release                      # scarturtlett.exe and scarturtlett-bench.exe
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo xtask policy                         # repository policy check, must be clean

cargo run --release -p scarturtlett -- play <game exe> --series-s
cargo run --release -p scarturtlett -- --help      # inspect, census, translate, warm, ...
cargo run -p scarturtlett-bench -- bench --label <name> --layer <name> --process scarturtlett.exe ...
cargo run -p scarturtlett-bench -- report --a <folder> --b <folder>
cargo run -p scarturtlett-bench -- probe
```

The toolchain is pinned in `rust-toolchain.toml`. `cargo xtask` is an alias
(`.cargo/config.toml`). `[profile.diag]` is the release build plus the
`diagnostics` feature (`--profile diag -p scarturtlett --features diagnostics`).

## Crates

Runtime, from Slim (`crates/`, `apps/scarturtlett`, `scripts/`):
- `scarturtlett-pe`: PE and COFF reader.
- `scarturtlett-formats`: texture layouts, compressed textures, audio codecs.
- `scarturtlett-core`: configuration, paths, logging, the guard that keeps
  derived data outside the repository.
- `scarturtlett-loader`: runs the console image natively; emulates console-only
  instructions.
- `scarturtlett-shader`: console shader translator (to DXIL).
- `scarturtlett-hle`: the system API the title imports (memory, storage,
  input, audio, files, graphics entry points).
- `scarturtlett-gpu`: D3D12.X on host D3D12: objects, command streams,
  submission, memory, textures, upscaling, frame generation.
- `scarturtlett-pipeline`: content-addressed cache of converted data.
- `scarturtlett-game`: what is specific to the title (containers, builds).
- `apps/scarturtlett`: the runtime command line (`play`, `warm`, `translate`...).

Ours:
- `crates/scarturtlett-metrics`: measurement library (log parsing, samplers, run
  records, comparison). No GPU or runtime code.
- `apps/scarturtlett-bench`: measurement command line (`bench`, `report`, `probe`).
- `xtask`: repository automation; `xtask/src/policy.rs` is the policy check.
- `tests/fixtures/fake-layer`: stand-in layer for the `bench` tests.
  `tests/fixtures/hle-probe` is the stand-in title of the loader tests (not a
  workspace member; the test builds it).

`docs/architecture.md` says how they fit together.

## Rules

- Never read, list or open the folder that holds the game. Documents say
  `<game dir>` and `<game exe>`; the executable path is only ever passed to a
  process as an argument. Local paths and notes go in `scarturtlett.toml` or
  `.local/`, both git-ignored.
- Never run a fork's launcher scripts that scan disks, copy saves or clear
  caches. Run forks only with isolated build, cache and data folders.
- Nothing from the Microsoft GDK or GDKX (documentation, headers, text) goes
  in the repository, not even short excerpts. Use your own words.
- No game files, binaries or DLLs. No constants derived from the game (shader
  hashes, offsets, skipped passes) in code we write. The Slim-origin tree is
  exempt from the policy check and holds some, as a recorded debt
  (`PROVENANCE.md`): do not add to it.
- Slim-origin crates keep their own lint tables and formatting
  (`rustfmt.toml` in each); do not mass-rewrite them. Ports from other forks go
  in `docs/ports.md`.
- Environment switches keep their `VICTORY_*` names. Every switch is documented
  where it is read and listed in `docs/switches.md`; no forgotten experiments.
- Test first: a failing test before the implementation.
- Measure before claiming: a memory or performance claim needs a file in
  `docs/perf/log/` with hypothesis, command, result and verdict.
- Nothing leaves the machine (push, pull request, issue, comment) without the
  person you work for approving that action.
- One issue per branch and pull request (`docs/status/issues.md` first). Never
  state a measurement or a test result you did not get.
- Keep this file under 100 lines, free of task status and personal preferences.
- Everything in the repository is in English, commit messages included.
- Run `cargo xtask policy` before every commit.

## Where things live

- Contribution flow: `CONTRIBUTING.md`; issue state: `docs/status/issues.md`;
  triage and labels: `docs/triage.md`; agent playbooks: `docs/agents/`
- Tools and when to use each: `docs/tools.md`; testers: `docs/testing.md`
- Architecture: `docs/architecture.md`; environment switches: `docs/switches.md`
- Ports from other forks after the import: `docs/ports.md`
- Performance method, baseline and per-change logs: `docs/perf/`
- Origin of the code and the debt: `PROVENANCE.md`; credits: `CREDITS.md`
