# scarturtlett

scarturtlett runs a console executable built for Xbox Series natively on Windows,
in Rust: the title's own x86-64 code is loaded into the process, its system API
is implemented here, and its D3D12.X graphics are translated to host D3D12.

**The main goal of the project is to use less RAM and less VRAM**, so that the
title runs on ordinary PCs, such as laptops with a 6 GB GPU. It comes with the
tooling that measures whether a change helped, and contributions that reduce
memory use are reviewed and merged first.

The runtime is the code of [VIctory-Slim_Shady](https://github.com/slim-shady110/VIctory-Slim_Shady),
renamed and carried on here (`PROVENANCE.md`; the family it belongs to is in
`CREDITS.md`). The measurement library and tool, the repository rules and the
documents are ours. The project is open source and licensed under
GPL-3.0-or-later.

## Status

The runtime runs the title on the reference PC (an RTX 3050 6 GB laptop), the
only machine it is developed on. Every other card is known through test
reports: if you have a different one, `docs/testing.md` says how to help.

The Slim-origin tree still holds some constants of its title, and several
pieces have licence questions, all listed in `PROVENANCE.md`. Until they are
settled the project publishes source only: no binary of the runtime is
released.

## Taking part

- **Testers**: run a session on your PC and send a report. `docs/testing.md`.
- **Contributors**, with or without an AI agent: `CONTRIBUTING.md`. Agents read
  `AGENTS.md`. Every change is tied to an issue; the state of all of them is in
  `docs/status/issues.md`.
- **No game files, and no links to the game, anywhere in the project.**

## Requirements

- Windows 11
- An NVIDIA GPU (other vendors are not tested)
- Rust, installed with [rustup](https://rustup.rs). The exact toolchain is
  pinned in `rust-toolchain.toml` and rustup installs it on first use.

## Game files

This repository contains no game files. You supply your own legally obtained
copy of the game, kept outside this repository. Nothing here is derived from
Microsoft's GDK or GDKX documentation or headers, and the repository policy
check (`cargo xtask policy`) rejects binaries, game files and SDK text.

Copy `scarturtlett.example.toml` to `scarturtlett.toml` (git-ignored) and point
it at your folders, or use the `VICTORY_GAME_DIR`, `VICTORY_CACHE_DIR` and
`VICTORY_DATA_DIR` variables. Every path must be outside the repository.

## Build

```powershell
cargo build --release
```

This makes `target\release\scarturtlett.exe` (the runtime) and
`target\release\scarturtlett-bench.exe` (the measurement tool). The release
profile uses thin LTO, so the first build takes a few minutes.

## Usage

The runtime:

```powershell
# Play the title (the file itself, <game exe>). F1 in the game is the settings
# menu, F3 the stats panel.
scarturtlett play <game exe> --series-s --dlss quality --fps 30
# Add or override a switch for one start (see docs/switches.md):
scarturtlett play <game exe> --set VICTORY_AMBIENT=1.0

# Make the host pipelines of earlier runs ahead of time, and the shader cache.
scarturtlett warm --used
scarturtlett shaders <game dir>

# Look at what the runtime covers, without running anything.
scarturtlett inspect <game exe> --imports
scarturtlett census <game dir> --missing
scarturtlett config
```

`scarturtlett --help` lists every command. A start with no command at all plays
the title that sits beside the program.

The measurement tool:

```powershell
# Run one measured session. Everything after -- starts the program.
scarturtlett-bench bench --label <name> --layer <name> --process scarturtlett.exe `
    (--log-dir <folder> | --log-file <file>) --out <run.jsonl> --seconds <N> `
    -- <command> <args...>

# bench exits with 0 for a complete run, 3 for a run that was recorded but did not
# complete (the process died, or the scene never started), 2 when a process with that
# image name is already running (nothing is started), and 1 for a usage or file error.
# bench starts the command in a job object and measures only a process that the
# command started; what is left running is ended when bench ends. A --out file that
# holds a run is not replaced unless --overwrite is given.
# Optional: --route, --steps-file, --keys-file, --scene-timeout, --enter-every,
# --process-wait, --attach-any, --warn-free-mb, --scene-draws, --loading-draws.

# Compare two folders of recorded runs and print a Markdown table.
scarturtlett-bench report --a <folder> --b <folder>

# List the runs of a folder, one row each, and check a warm-up folder.
scarturtlett-bench report --runs <folder> [--vram-budget-mb <N>]
scarturtlett-bench report --check-warm <folder>

# Print the adapters, their memory budgets and the features they support.
scarturtlett-bench probe
```

How measurements are taken, and the results so far, live in `docs/perf/`.

## Documentation

- `docs/testing.md`: for testers: running a session and reporting it
- `docs/tools.md`: every tool the project uses and when to use it
- `docs/triage.md`: how reports become defects, the labels, merging
- `docs/status/issues.md`: what is known, claimed and fixed (generated)
- `docs/architecture.md`: the crates and how they fit together
- `docs/switches.md`: the `VICTORY_*` environment switches of the runtime
- `docs/ports.md`: what was ported from other forks after the import
- `docs/perf/`: measurement method, baseline and one log per measured change
- `CONTRIBUTING.md`: how to contribute; `AGENTS.md`: the rules for AI agents
- `CREDITS.md`: the projects this work builds on
- `PROVENANCE.md`: where the code came from, and what is still owed
