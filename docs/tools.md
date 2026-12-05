# Tools

Every tool the project uses, what it is for, and when to reach for it. Use what
is here before you build a new measurement: most questions about memory and
frame time already have a tool.

## At a glance

| Question | Tool |
|---|---|
| Does the change build, pass and follow the rules? | `cargo` checks, `cargo xtask policy` |
| What can this card do, and how much memory does it give us? | `scarturtlett-bench probe` |
| Did a change use less memory or make frames faster? | `scarturtlett-bench bench` and `report` |
| Where does the process's memory go? | the F3 panel, the log, VMMap, Windows Performance Recorder |
| What does one frame cost the card? | frame capture and replay (`docs/replay.md`) |
| What does the title import, and what do we cover? | `scarturtlett inspect`, `census` |
| Which shaders can the translator not handle? | `scarturtlett translate` |
| What did a tester's machine do? | `scripts/test-report.ps1` |
| What is known, claimed and fixed? | `scripts/issue-digest.ps1`, `docs/status/issues.md` |

## Build and checks

| Command | What it does |
|---|---|
| `cargo build --release` | Builds `scarturtlett.exe` and `scarturtlett-bench.exe` (thin LTO; the first build takes minutes). |
| `cargo build --profile diag -p scarturtlett --features diagnostics` | The release build plus debug logs and the debugging switches (frame capture, dumps). Slower; never measure with it unless the log says so. |
| `cargo test --workspace` | Every test that needs no game and no particular card. Tests that need a real adapter are `#[ignore]` and run with `-- --ignored --test-threads=1`. A few tests of `scarturtlett-gpu` and `scarturtlett-loader` touch the process's own memory or code and now and then fail beside the others: if one does, run again with `-- --test-threads=1`, as CI does. |
| `cargo clippy --workspace --all-targets -- -D warnings` | Lints. The Slim-origin crates carry their own lint tables. |
| `cargo fmt --all -- --check` | Formatting of our crates. The Slim-origin crates are not formatted (`rustfmt.toml` in each): never reformat them. |
| `cargo xtask policy` | The repository policy check (`xtask/src/policy.rs`): no binaries, no game files or paths, no SDK text, no title constants in code of ours. Must be clean before every commit. |

The same five checks run in CI (`.github/workflows/ci.yml`) on every push and
pull request. The toolchain is pinned in `rust-toolchain.toml`.

## The runtime: `scarturtlett.exe`

`scarturtlett --help` lists every command; each has its own `--help`.

| Command | Use |
|---|---|
| `play <game exe>` | Runs the title with the project's settings. `--series-s`, `--res`, `--dlss`, `--framegen`, `--fps`, and `--set VICTORY_NAME=value` for any switch. |
| `shaders <game dir>` | Translates every shader into the cache ahead of time. Once per change of the translator. |
| `warm --used` | Makes the host pipelines of earlier sessions so the driver's cache has them. Needs no game files. Once per change of the translator or the driver. |
| `config` | Prints the resolved configuration (folders) and checks it. |
| `inspect <game exe>` | Summarises a PE image: headers, sections, imports, build id. |
| `census <game dir>` | The imports of every image and which ones the runtime covers (`--missing`). |
| `translate`, `shader-info` | Runs shaders through the translator and reports what it cannot handle; shows a container's layout. |
| `upscaler-check` | Checks Streamline, DLSS and frame generation on this PC without the title. |
| `get-dlss` | Fetches NVIDIA's DLSS files from NVIDIA's GitHub (`scripts/get-nvidia-sdks.ps1`). They are NVIDIA's and never part of the repository. |
| `replay` | Diagnostics builds only: runs a recorded frame again without the title (`docs/replay.md`). |

In the game:

- **F1**, the settings menu. What it saves goes to `scarturtlett-settings.txt`
  under `%LOCALAPPDATA%\scarturtlett` (or `VICTORY_HOME`). That file is part of
  the configuration of a run: two runs with different files are not comparable.
- **F3**, the stats panel: frame rate, memory and texture counters, drawn on the
  picture so a screenshot carries them.

The log of each start is `%LOCALAPPDATA%\scarturtlett\logs\play-<date>-<pid>.log`
(the ten newest are kept). Its first lines list the switches of the run; the
periodic lines give frame time, the card's memory against its budget, and the
process's memory by origin. `VICTORY_LOG` filters it (`docs/switches.md`).

Every `VICTORY_*` switch is listed in `docs/switches.md` and documented where
it is read.

## Measurement: `scarturtlett-bench.exe`

The method, with its rules for a fair comparison, is `docs/perf/method.md`.
Read it before you publish a number.

| Command | Use |
|---|---|
| `probe` | Prints each adapter: vendor, dedicated memory, the local and non-local budgets, and the features the runtime cares about. The first thing to run on a new machine. |
| `bench` | Runs one measured session in a job object and records it as a `.jsonl` file: process memory, the card's memory, frame times, whether the scene started. Follows the runtime's log; can replay a route of key presses (`--route`, `--keys-file`). |
| `report --a <dir> --b <dir>` | Compares two sets of runs and prints a Markdown table with a verdict per metric. |
| `report --runs <dir>` | One row per run with every figure; `--vram-budget-mb` adds the share of samples above the card's budget. |
| `report --check-warm <dir>` | Says whether warm-up runs show a warm cache, so that a comparison does not measure shader compilation. |

A performance or memory claim in a pull request is a file in `docs/perf/log/`
with the hypothesis, the exact commands, the `report` table and a verdict,
"refuted" included. `docs/perf/baseline.md` is the reference the logs compare
with.

## Looking inside a frame

- **Frame capture and replay** (`docs/replay.md`): record one frame of host
  D3D12 work, run it again without the title, edit it and time it.
- **Probes** (`crates/scarturtlett-gpu/examples/`): small programs that ask a
  card one question and need no game. `section_probe` (can the driver take the
  page pool's memory as a heap, and at what cost), `lut3d_probe` (3D texture
  filtering), `capture_probe` (what a recorded frame bound for a pipeline).
  Run with `cargo run --release -p scarturtlett-gpu --example <name>`. A
  tester may be asked to run one on a card we do not have.

## Looking inside the process's memory

These are external tools, not part of the repository:

- **VMMap** (Sysinternals): a snapshot of the address space by type (private,
  mapped, image), to see which kind of memory grew.
  `vmmap64 -accepteula -p <pid> <file>.mmp`.
- **Windows Performance Recorder and Analyzer**: `wpr -start VirtualAllocation
  -filemode` (as administrator) records every reservation and commit with its
  call stack; it answers "who allocated this".
- **Task Manager / Process Explorer**: dedicated and shared GPU memory per
  process, for a quick look. The runtime's own log line and `bench` are what
  count as a measurement.
- **Vendor tools** (NVIDIA Nsight Graphics, PIX on Windows, RenderDoc) open a
  D3D12 process for frame debugging. Captures made with them hold the title's
  data: never attach one to an issue or commit one.

## Scripts

| Script | Use |
|---|---|
| `scripts/test-report.ps1` | For testers: writes `scarturtlett-report.md` with the build, the machine, the adapters, the menu's settings and the end of the newest log, user name hidden (`docs/testing.md`). |
| `scripts/issue-digest.ps1 -Repo <owner/name>` | Writes `docs/status/issues.md` from the GitHub issues: ready, claimed, fixed and waiting for a tester, verified, and the hardware of the reports. |
| `scripts/github-labels.ps1 -Repo <owner/name> [-Apply]` | Creates or updates the labels of `.github/labels.json`. |
| `scripts/get-nvidia-sdks.ps1` | Fetches NVIDIA's DLSS and frame generation files from NVIDIA. |

## AI agents

The project is written with AI agents and expects contributions made with
them. What an agent needs is in the repository:

- `AGENTS.md`: the rules for any agent (Claude Code, Codex, Cursor, Copilot and
  others). `CLAUDE.md` adds the commands and the map of the code.
- `docs/agents/`: playbooks any agent can follow. `fix-issue.md` works one
  issue from claim to pull request, `triage.md` consolidates new test reports
  into defects, `review-pr.md` reviews a pull request against the rules.
- `docs/status/issues.md`: the state of every issue in one page, for an agent
  that has no access to GitHub.

`CONTRIBUTING.md` says how a person and an agent share the work, and what the
person stays responsible for.
