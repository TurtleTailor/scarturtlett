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

## Measured

What the default settings give on the reference PC (i5-13450HX, RTX 3050 6 GB laptop, 32 GB RAM,
Windows 11), three measured runs a side of 100 s on a fixed route with warm caches. Numbers only;
the method, every run and the commands are in
[`docs/perf/log/2026-12-05-default-settings-frame-generation.md`](docs/perf/log/2026-12-05-default-settings-frame-generation.md).

```powershell
# With frame generation (FSR 3, 2x): what `play` starts with on a card without DLSS frame generation
scarturtlett play <game exe> --series-s --dlss performance --framegen 2 --fg-type fsr --fps 30
# Without (if the F1 menu saved frame generation on, add: --set VICTORY_FRAMEGEN=0 --set VICTORY_FSR_FRAMEGEN=0)
scarturtlett play <game exe> --series-s --dlss performance --no-framegen-ready --fps 30
```

| Median of three runs (min-max) | Frame generation on | Frame generation off |
|---|---|---|
| Rendered frames a second | 13.6 (13.4-14.5) | 14.3 (14.2-14.6) |
| Five-second means inside a run, fps | 9.1 to 19.4 | 8.4 to 21.7 |
| Frame time, median of a run, ms | 73.6 (69.0-74.7) | 70.5 (68.7-70.8) |
| Process RAM (private bytes), peak, MB | 19911 (19890-20169) | 19772 (19665-19910) |
| Process video memory, median, MB | 4789 (4670-4806) | 4598 (4575-4617) |
| Card's video memory, all processes, median, MB | 5186 (5161-5323) | 5074 (5000-5229) |
| Samples of that above the card's 5233 MB budget, per run | 22%, 17%, 88% | 49%, 0%, 0% |
| Runtime's own lines over the budget it is given | 0% | 0% |
| Free RAM of the PC, lowest, MB | 34 to 454 | 154 to 664 |

What this shows, and what it does not:

- The title runs on a 6 GB card at about 14 rendered frames a second in this scene. The runtime
  keeps to the budget it is given, but with other programs open the card as a whole was over its
  budget in part of four of the six runs, and a 32 GB PC was nearly out of free RAM.
  **The frame rate is not steady yet**: it moves between about 8 and 22 fps within a run.
- Frame generation does not change the rendered frame time, and costs about 190 MB of video memory.
  The log counts every present of the runs as going through it, none failed; how many frames
  reach the screen is not measured here.
- Removing the 30 fps cap changed nothing in three runs.
- The process uses about 20 GB of RAM. Bringing that and the video memory down is the project's
  main goal.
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

## Step by step

The setting the reference PC is played with: the Series S profile, DLSS at
quality, frame generation. It is the picture we like best there; it is not the
measured setting of the table above, and it has no measurement of its own yet.

1. Build (above), then open a PowerShell in the repository's folder.
2. Fetch NVIDIA's DLSS and Streamline files (they are not in the repository):

   ```powershell
   target\release\scarturtlett.exe get-dlss
   ```

3. For FSR 3 frame generation, put AMD's two FidelityFX DLLs
   (`amd_fidelityfx_loader_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`)
   in a `fidelityfx` folder beside `scarturtlett.exe`. You fetch them yourself
   from AMD's FidelityFX SDK.
4. Translate the shaders, once per build (a few minutes):

   ```powershell
   target\release\scarturtlett.exe shaders <game dir>
   ```

5. Play:

   ```powershell
   target\release\scarturtlett.exe play <game exe> --series-s --dlss quality --framegen 2 --fg-type auto --fps 30
   ```

   `--fg-type auto` takes DLSS Frame Generation where the card has it and FSR 3
   (2x) elsewhere; `--fg-type fsr` asks for FSR 3. F1 in the game is the settings
   menu, and what it saves wins over these options on the next start.
6. After the first session, quit and make its pipelines ahead of time, so that
   the next one stutters less:

   ```powershell
   target\release\scarturtlett.exe warm --used
   ```

7. Optional, on an RTX 30 or 20: DLSS Frame Generation in place of FSR 3 with
   MFG Unlocker, a third-party file that is not part of this project
   (`docs/testing.md`, "Useful extras"). The command of step 5 stays the same.

If the picture is too slow, `--dlss balanced` or `--dlss performance` renders
fewer pixels. `docs/testing.md` has the longer guide and how to report a session.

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
