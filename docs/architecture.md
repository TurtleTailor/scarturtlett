# Architecture

scarturtlett is one Cargo workspace with two parts: the runtime, which is the
VIctory-Slim_Shady code base renamed (`PROVENANCE.md` records where it came
from and what is owed), and the measurement tooling, which is ours. This page
says what is in it and how the pieces fit.

## Workspace

| Member | Kind | Origin | Responsibility |
|---|---|---|---|
| `crates/scarturtlett-pe` | library | Slim | Read-only analysis of PE32+ images and COFF import libraries. |
| `crates/scarturtlett-formats` | library | Slim | Platform data formats: tiled texture layouts, BCPack textures, XMA2 and Opus audio. Pure: bytes in, bytes out. |
| `crates/scarturtlett-core` | library | Slim | Shared plumbing: configuration (`scarturtlett.toml`, the `VICTORY_*` path variables), the guard that keeps derived data outside the repository (`.scarturtlett-root`), logging. |
| `crates/scarturtlett-loader` | library | Slim | Runs the console image's x86-64 code natively inside the process: prepares a patched copy, maps it as a module, binds every import through a resolver, emulates the console-only CPU instructions, keeps the crash log. |
| `crates/scarturtlett-shader` | library | Slim | Console shader containers (DXBC with Xbox additions, GFX10 code) to host shaders (DXIL). Its translation fingerprint keys the shader cache. |
| `crates/scarturtlett-pipeline` | library | Slim | Content-addressed cache of converted data. |
| `crates/scarturtlett-game` | library | Slim | What is specific to the title: container formats, known builds. |
| `crates/scarturtlett-gpu` | library | Slim | D3D12.X on host D3D12: the console graphics objects, recorded command streams, submission, descriptor heaps, texture pools and the card budget, memory aliasing and mirroring, pipelines and their cache, DLSS and FSR 3 frame generation, the presentation window. |
| `crates/scarturtlett-hle` | library | Slim | Our implementation of the system API the title imports: memory (XMem), storage (DirectStorage), input, audio, saves, offline network, lifecycle, files, and the entry points of the graphics crate. The resolver tries these modules first, then the host. |
| `apps/scarturtlett` | binary | Slim | The runtime command line: `play`, `run`, `warm`, `translate`, `shaders`, `inspect`, `census`, `config` and others (`--help`). |
| `crates/scarturtlett-metrics` | library | ours | Measurement: parsing the runtime's log lines, sampling process, system and GPU numbers, the on-disk record of a measured session, the summary of a run, the comparison of two sets of sessions. No GPU or runtime code; the samplers (Win32 and `nvidia-smi`) sit behind the default-on `samplers` feature. |
| `apps/scarturtlett-bench` | binary | ours | The measurement command line: `bench`, `report`, `probe`. |
| `xtask` | binary | ours | Repository automation, run as `cargo xtask`. `policy` rejects binaries, game files, SDK text and game-derived constants. |
| `tests/fixtures/fake-layer` | test binary | ours | Imitates a layer for the `bench` tests: a window that closes on request and a log in the format of the real ones, in modes that finish, crash or never reach the scene. Never shipped. |
| `tests/fixtures/hle-probe` | test fixture | Slim | A stand-in for a console executable that the loader's integration test builds and loads. Not a workspace member. Never shipped. |

Dependencies between the workspace crates (an arrow reads "uses"):

- no workspace dependency: `scarturtlett-pe`, `scarturtlett-formats`,
  `scarturtlett-core`, `scarturtlett-shader`, `scarturtlett-game`,
  `scarturtlett-metrics`;
- `scarturtlett-pipeline` -> `scarturtlett-core`;
- `scarturtlett-loader` -> `scarturtlett-core`, `scarturtlett-pe`;
- `scarturtlett-gpu` -> `scarturtlett-formats`, `scarturtlett-pipeline`,
  `scarturtlett-shader`;
- `scarturtlett-hle` -> `scarturtlett-gpu`, `scarturtlett-loader`,
  `scarturtlett-pe`, `scarturtlett-formats`;
- `apps/scarturtlett` -> `scarturtlett-core`, `scarturtlett-pe`,
  `scarturtlett-loader`, `scarturtlett-hle`, `scarturtlett-shader` (with its
  `host` feature), `scarturtlett-game`, `scarturtlett-formats`;
- `apps/scarturtlett-bench` -> `scarturtlett-metrics`; nothing in the runtime
  depends on the measurement crates, and they depend on nothing of the runtime.

The graphics crate sits under the system API crate: `scarturtlett-hle` exports
the console graphics entry points that call into `scarturtlett-gpu`, and the
two share the frame counters the log reports. The loader knows nothing of the
GPU; it asks an `ImportResolver`, which `scarturtlett-hle` implements.

## Lints and formatting

The Slim-origin crates carry their own `[lints]` tables (the allowances they
were written against, plus those that the newer toolchain adds) and a
`rustfmt.toml` with `disable_all_formatting` in each crate folder. Our crates
use the workspace table and are formatted by `cargo fmt`. The reason is in
`PROVENANCE.md`: ports from other forks stay a small diff, and nothing is
rewritten to satisfy a new lint.

## How a title is started

`scarturtlett play <game exe>` (or `scarturtlett` started with no command, which
plays the title beside it) is where the crates meet. `apps/scarturtlett/src/play.rs`
builds the settings of a run (a table of `VICTORY_*` defaults, what the F1 menu
saved in `scarturtlett-settings.txt`, then `--set NAME=VALUE`) and clears every
other `VICTORY_*` variable; `run.rs` then:

1. checks the CPU (AVX2), waits for a previous instance of a relaunching title,
   loads the configuration, and starts NVIDIA Streamline (DLSS, frame
   generation) if asked;
2. reads the executable, has the loader `prepare` a patched copy, and writes it
   to the images folder of the cache;
3. loads the copy as a real module, maps the title's own DLLs, and binds every
   import through the `scarturtlett-hle` resolver (our modules, then the host,
   then a stub that reports the call);
4. runs the title's entry point on a thread with the stack size the image asks
   for. From then on the title's graphics calls reach `scarturtlett-gpu`, which
   runs them on a host D3D12 device, and its shaders are translated into the
   shader cache (`<cache>\shaders`); `scarturtlett warm` makes the host
   pipelines of earlier runs ahead of time.

The log (`play-<date>-<pid>.log`, under `%LOCALAPPDATA%\scarturtlett\logs`, or
`VICTORY_HOME`) carries a frame summary about every five seconds; that is what
`scarturtlett-bench` reads.

## How the measurement tools fit together

```
runtime under test --(log file)--> bench --(JSONL run record)--> report --> Markdown table
                        process, system and GPU samples ----^
```

- `bench` starts the program in a job object, follows its log, samples the
  process, the machine and the GPU once per second, and writes one record file
  per session, line by line, so a crash still leaves a usable file. It measures
  only a process that the command started (in the job), and ends everything in
  the job when it ends. A session that ends early is kept and marked incomplete.
  It works with the runtime of this repository (`--process scarturtlett.exe`)
  and with any fork of the family that writes the same frame lines.
- `report` reads two folders of records and compares them per range of draws per
  frame (and on the memory and video memory figures), with medians and spread,
  and the number of frame lines behind each value. It says "no difference" when
  the ranges of the runs overlap, prints `insufficient data` when a side has too
  few complete runs, and warns when the two sides are on different routes.
  `report --runs` lists the runs of a folder, and `report --check-warm` applies
  the warm-cache criterion of `docs/perf/method.md`.
- `probe` prints the capabilities and memory budget of each GPU adapter.

The method, the baseline and the log of every measured change are in
`docs/perf/`.

## Boundaries

- Anything specific to one game belongs in a profile that the user keeps outside
  the repository. The Slim-origin tree still holds some constants of its title:
  it is exempt from `cargo xtask policy` as a recorded debt (`PROVENANCE.md`),
  and code we write adds none.
- Code that comes from other projects is listed in `PROVENANCE.md` and
  `CREDITS.md`; ports made after the import are in `docs/ports.md`.
- Every measurement claim has a file in `docs/perf/log/`.
- Every environment switch has a row, or a group row, in `docs/switches.md`.
