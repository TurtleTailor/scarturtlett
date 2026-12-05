# Performance measurement method

This document says how the compatibility layers are measured on this PC, so that
a number written in `docs/perf/baseline.md` or in a `docs/perf/log/` entry can be
repeated. The tool is `scarturtlett-bench bench` (records one run) and
`scarturtlett-bench report` (compares two sets of runs, lists the runs of a folder,
checks that a cache is warm). The numbers themselves are in `baseline.md`, not
here.

**Units.** Every size labelled `MB` in the tool's output, in the run records and
in these pages is a mebibyte (1024 x 1024 bytes), the unit that Windows tools
label `MB`. The `GB` of the design spec is a gibibyte in the same way: its 5.1 GB
VRAM line is the 5233 MB budget that `probe` reports on this PC, and its 19.4 GB
is about 19,865 MB.

## What is compared

Four layers that run the same title are measured, each from its own build:

| Name in labels and folders | What it is |
|---|---|
| `slim` | The Slim_Shady fork, the build the maintainer plays with |
| `lite` | The VIctory-LITE fork |
| `smokin` | The SmokinDoinkV1 fork |
| `nvidia` | The VIctory-NVIDIA tree, from which the forks derive |

All four run the Series S profile with frame generation off. The title is the
user's own copy, passed to every launcher as `<game exe>`; nothing in this
repository says where it is.

## Preconditions

- No process with the image name that is measured (`victory.exe`) is running.
  `bench` itself refuses (exit code 2) when one is, and the driver scripts check
  first. One game process at a time for the whole session. A cargo build is never
  started while a run is in progress.
- At least 40 GB free on `C:` before the session starts; the session stops if it
  falls below 15 GB.
- The machine is the one in `docs/perf/baseline.md` (laptop, i5-13450HX,
  RTX 3050 6 GB, 32 GB RAM, Windows 11). `scarturtlett-bench probe` runs and prints the
  adapter budget; its local-memory budget (5233 MB on this PC at the time) is
  what "VRAM against budget" refers to. The budget is what Windows offers at
  that moment and it moves: the room lines of the Slim_Shady runs print budgets
  between 4946 and 5233 MB.
- Nothing else heavy runs while a measured run is going. A normal (not
  elevated) window, as the layers ask.
- **Free memory.** Record the free RAM and the system commit before the first
  run. `bench` takes a sample of the machine before it starts the command (it is
  in the run header as `pre_launch`) and prints a warning when the free RAM, or
  the room left under the commit limit, is below `--warn-free-mb` (default 4096
  MB; that figure is a starting value, and the maintainer sets the one to keep). A
  run that starts below it pages, and its frame times include that. The tool does
  not refuse such a run: `report --runs` shows the commit at the start of the
  scene, the smallest commit headroom and the smallest free RAM of every run, so
  the condition is on record, and `baseline.md` says it for each layer.

## Isolation

Nothing a run writes may touch the maintainer's saves or caches.

- **Builds.** LITE, Smokin and NVIDIA are built once, from inside the fork's
  folder, with `cargo build --release --locked -p victory --target-dir
  <bench>\build-<layer>`: the fork's sources and its own `target` folder are not
  touched. Slim_Shady is the prebuilt release the maintainer uses.
- **Shader cache.** One folder per layer under `<bench>`. Slim_Shady's is a copy of
  the maintainer's current cache; its `build-<hash>` subfolder keeps its name, because
  that launcher deletes caches of any other hash inside the folder it is given and
  the folder it is given is the copy. The other three are filled once, before any
  run, with the layer's own `victory shaders <game folder>` (about three and a half
  minutes each), with the switches that go into the translation key of that layer
  set the way its launcher sets them.
- **Data (saves).** Every run gets a fresh copy of one template data folder, named
  after the run. The template already holds the title's first-run configuration;
  a folder without it makes the title stop at its own first-run setup. The folder
  the maintainer plays with is never used.
- **Logs.** Slim_Shady writes `play-<date>-<pid>.log` to the shared log folder,
  where only the ten newest are kept, so each run's log is copied next to the run
  right after the run. NVIDIA is started with its home folder under `<bench>`, so
  its logs, its settings file and anything it would fetch stay there. LITE and
  Smokin write no such file: LITE's standard error is redirected to a file, and
  Smokin is told to append its log to a file (`VICTORY_LOG_FILE`); `bench` follows
  that file with `--log-file`.
- **Log encoding.** `bench` reads the log as text in UTF-8. Terminal colour codes
  (`ESC [ ... m`) are removed from every line before it is read, so a log written
  with colours is fine (set `NO_COLOR=1` anyway where the layer honours it). A log
  in UTF-16 is not understood: Windows PowerShell 5.1 writes UTF-16 for `>` and
  `*>`, so redirect the standard error with `cmd` (`2> file`) or write the file
  with `-Encoding utf8`. `bench` prints a warning after 200 log lines of which
  none was understood, since otherwise the run would end `scene never started`
  after 420 s with no hint.
- **Downloads.** None. The layers that use DLSS load the copies of NVIDIA's files
  that already sit beside the Slim_Shady build (`VICTORY_STREAMLINE_DIR`);
  frame generation is off, so no AMD files are asked for; standard input of the
  NVIDIA build is empty, so no download question can be answered.

## Which process is measured

`bench` creates a Windows job object before it starts the command and starts the
command inside it. Everything the command starts is in the job. `bench` attaches
to, samples, closes and terminates **only processes that are in the job**:

- A process with the image name that is already running when `bench` starts is
  not touched: `bench` refuses to start (exit code 2).
- A process with the image name that appears outside the job (the maintainer starts
  his own game while a run is waiting, say) is ignored and never closed or
  terminated. If the command fails and the maintainer's copy is the only one that
  runs, the run ends `process never appeared`.
- A launcher that runs a short helper of the same image first (Smokin's launcher
  runs `victory.exe config` unless told `-SkipShaders`; the NVIDIA build runs
  `victory.exe shader-model`) is handled: when the attached process exits before
  the scene and no frame line was recorded from it, `bench` looks for the next
  process of the image in the job (until `--process-wait`, measured from the
  start of the command) and measures that one. Of several processes of the image
  in the job, the one with the most private memory is measured and the others are
  named on screen.
- A command that exits with an error code and leaves nothing running in the job
  ends the run at once as `command exited with code N before the process
  appeared`. A command that exits with code 0 is waited for until `--process-wait`
  (240 s by default): a launcher may exit after it has started the program.
- Ctrl-C (or Ctrl-Break) writes the run as `interrupted`, ends everything in the
  job and exits with code 3. A second one ends `bench` at once. In every case,
  including a crash of `bench` or the end of its process by any means, Windows
  ends what is left in the job (the job is created with kill-on-close), so no
  game or launcher is left running.
- At the end of a run the measured process is asked to close (and terminated 15 s
  later if it has not exited), every other process of the image in the job is
  closed the same way, the command is given 5 s to end by itself, and what is
  still running is ended with the job.
- `--attach-any` also accepts a process of the image that is not in the job, for a
  launcher that starts the program outside it (through a service or WMI). It is
  not needed for the four layers of the baseline. With it, a process that
  `bench` did not start can be measured and, at the end, closed and terminated:
  use it only when nothing else of the image runs.

The command is put in the job right after it is spawned, so a child that the
command starts in the first instants (before the assignment) is not in the job;
the launchers of the layers do not.

## The routes

Both routes start the layer, let `bench` press Enter every 8 s until the scene
starts, and record from the moment the scene starts.

- **Scene start.** The scene has started when two frame lines in a row report at
  least 1000 draws per frame (`--scene-draws`, default 1000, written in the run
  header; the default was chosen for this one title). A run whose scene does not
  start within 420 s of the process appearing is incomplete (`scene never
  started`). Below 200 draws per frame (`--loading-draws`) the process counts as
  still loading and gets Enter.
- **`cell`.** After the scene starts, a recorded walk is replayed through the keys
  file: key lines at given seconds after the scene starts (the first at 95 s, the
  last near 196 s), so the first 95 s or so are spent standing still and then the
  character walks. Measured for 200 s. Only layers that read `VICTORY_KEYS_FILE`
  can play it: `slim`, `smokin` and `nvidia`.
- **`still`.** No key steps. Measured for 190 s. It is the only route a layer with
  no key injection can run: `lite` reads no `VICTORY_KEYS_FILE`, so for it the
  Enter lines of `bench` do nothing and the title must pass its start screens by
  itself, which it did in four of five attempts (one stayed at the title screen for
  the whole 420 s).

This session measured `cell` for `slim`, `smokin` and `nvidia`, and `still` for
`lite` only. A comparison of `slim-cell` with `lite-still` therefore compares
different routes: `lite` never walks. Only memory, video memory against the
budget and the frame-time bands that both sides populate can be compared at all,
and the comparison is indicative only. `report` says so: when the two sides'
routes differ it prints the line `Routes differ (A: cell, B: still): frame-time
rows are indicative only.` under the run counts, and a folder that mixes layers or
routes within one side is refused (exit code 1) unless `--allow-mixed` is given,
in which case the report says that the runs were pooled.

A run is **complete** when its `End` record says so: the scene started and the
measured time passed with the process alive. Anything else is incomplete and is
left out of the comparison by `report`, which names it. An incomplete run is
repeated once; if the repeat also fails, both stay on record.

## Warm cache

A run that has to make pipelines while it is measured measures the compiler, not
the layer. So each layer is warmed first: 190 s `still` runs, discarded, labelled
`warmup-<layer>-<n>`. The cache counts as warm when the median of `being_made`
(host pipelines still being made, from the frame line, over the lines after the
scene start) is 0 in a run that follows the first one; the first run only fills
the cache and never decides. The warm-up is repeated until that holds, at most
three runs. The measured runs then report their own median; a run whose median
is above 0 is kept, flagged in the baseline, and not repeated: a walk that
reaches places the warm-up did not can make pipelines legitimately.

`scarturtlett-bench report --check-warm <folder of one layer's warm-up runs>` applies
exactly this to the run files of the folder in file name order, prints the median
and maximum of each, and exits with 0 when the cache is warm and 3 when it is not
(and says whether another run is allowed). `scarturtlett-bench report --runs <folder>`
prints the same figures for measured runs, with a `Warm` column (`yes` when the
median is 0).

## Runs a side, alternated

A verdict needs two complete runs on each side (`Insufficient` otherwise). The
runs of the layers are interleaved, not done layer by layer, so that heat, the
driver and whatever else changes during the session fall on every layer alike:
`slim, smokin, nvidia, slim, smokin, nvidia` for `cell`. A pause of 30 s separates
two runs.

**Two runs per side, alternated.** With only two, the min–max overlap test is a
weak one. A verdict of "better" means the two ranges did not overlap, and nothing
stronger: it is not a significance test, and two runs cannot say how large the
spread of a layer really is. "No difference" means the ranges overlapped, not that
the layers are equal. Three or more runs per side are better and the same tool
takes them.

## Metrics and the verdict rule

For every complete run, over the samples after the scene start (samples are taken
once a second from the moment the process is found, and the ones before the scene
are on record but not summarised):

- the median frame time in each of five bands of draws per frame (1–3k, 3–4.5k,
  4.5–6.5k, 6.5–9k, 9k and more); frame times are only comparable between frames
  that draw about the same, and a band with no frame on a side has no number. A
  frame line is the mean of about five seconds, so a band value is a median of
  such means, and a run has about 35 frame lines in all. `report` prints the
  number of frame lines behind each run's band value (`n=25+24`, one number per
  run), and **a run with fewer than 3 frame lines in a band does not count
  towards that band's verdict** (the number is still shown): four five-second
  means are not a measurement of the band;
- **private MB, peak**: the highest private bytes of the process, sampled once a
  second. **Private bytes leave out memory that the process maps from shared
  sections**, which is how aliased or mirrored memory is normally mapped and how
  the planned memory mirror will be mapped. That memory is in the working set and
  in the system commit but not in private bytes, so a layer that moves memory
  into sections looks smaller here. The record therefore also holds:
- **working set MB, peak** of the process (what is resident, shared sections
  included), and the **system commit MB, peak** of the whole machine, its rise
  above the sample taken before the launch (`system commit above pre-launch MB,
  peak`; needs a run recorded with the pre-launch sample), the smallest
  **commit headroom** (commit limit minus commit charge: low means that the
  machine was out of memory and paging) and the smallest free RAM;
- **adapter-wide dedicated VRAM, MB, median**: the dedicated video memory in use
  on the whole adapter, all processes together, desktop included, from
  `nvidia-smi` once a second. **It is not a per-process figure and it saturates:**
  it cannot exceed the adapter's total (6144 MB here), and a demand above that goes
  to shared memory, which `nvidia-smi` does not report, so a layer that needs more
  than the card holds reads the same as one that needs exactly that. A median
  close to the total (Slim_Shady and VIctory-NVIDIA read about 5900 of 6144) says
  that the card is full, not by how much it is over;
- **process dedicated VRAM, MB** (median and peak, and the shared GPU memory the
  process has given, peak), from the Windows performance counters; see "Per-process
  video memory" below. Runs recorded before the counters were added do not have it;
- the **over-budget share of room lines**: the share of the layer's own "texture
  queue room" lines whose in-use figure is above the budget printed *on the same
  line*. They are the layer's own figures (the in-use figure is the first term of
  the sum the layer builds, and follows the layer's reading of its video memory
  use), and the budget moves during a run. It is not the share of lines that said
  `no room`, which is a separate figure (`report --runs` shows both). Only a layer
  that writes those lines has it; for the others the table shows a dash;
- the median number of textures waiting in the queue, and the median number of
  draws dropped per frame (draws left out for lack of a host pipeline: a layer
  that drops more renders less, and gains obtained by rendering less do not
  count).

`report` takes one value per run for each metric and compares two sides with one
rule, lower being better everywhere: fewer than two complete runs with a value
that counts on a side, **insufficient data**; the [min, max] ranges of the two
sides overlap (touching counts as overlapping), **no difference**; otherwise the
side with the lower median is **better**. The rule says nothing about how large a
difference matters, only whether it lies outside the spread of the runs.

## Per-process video memory

The spec asks for video memory to be judged per process against the DXGI budget,
with `nvidia-smi` secondary. `bench` samples it through the Windows performance
counters `\GPU Process Memory(pid_<pid>_*)\Dedicated Usage` and `Shared Usage`
(the counters that Task Manager shows), read through PDH. There is one instance
per process and adapter, named by the adapter's LUID; the sample is the instance
where the process holds the most dedicated memory, with the shared usage of the
same adapter. A process with no instance (it holds no GPU memory yet) gives no
sample, which is not zero.

What was tried and what it showed, on this PC (RTX 3050 6GB Laptop GPU, driver
610.88, Windows 11 build 26200): an ignored test of a probe that this repository no longer carries (it is at the tag `from-scratch-core`; `cargo test --
--ignored per_process --nocapture`) creates a D3D12 device and holds a 512 MiB
committed buffer in video memory. Before the buffer the process showed 13 MB of
dedicated usage; with it, 525 MB (13 + 512), and 29 MB of shared usage. One sample
takes well under a millisecond. This verifies the counters for a process of this
program. **Not verified:** the counters were not read for any layer, because no
layer was run in this fix wave, so what a layer's own figure looks like (and
whether a layer that shares memory between processes is counted once) is not
known yet.

## Settings that differ between the layers

The layers do not render the same picture and do not carry the same memory
settings. The difference is part of the result, not a footnote, and the baseline
quotes it next to the numbers.

| Layer | Upscaler | Scene size asked for | Frame cap | Source |
|---|---|---|---|---|
| `slim` | DLSS Super Resolution, performance mode | not logged | 30 (`--fps 30`) | `# console=series-s ... switches:` line of its log |
| `nvidia` | DLSS Super Resolution, performance mode | 540p inside a 1920x1080 picture (`VICTORY_MENU_S_RES=540` in its switches line) | 30 (`--fps 30`) | same line |
| `lite` | the title's own upscaler, `VICTORY_OWN_UPSCALER=1` | render scale 0.5 of 1920x1080 | none set | its launcher; loader lines in its log |
| `smokin` | the title's own upscaler (kind 6) | render scale 0.5 of 1920x1080, with a 3840x2160 interface plane; its own note says a scale below 2/3 can leave the render size at 2/3, which was not checked | none set | loader lines in its log |

The upscaler is the one thing the `slim` and `nvidia` rows share. The DLSS lines of
both logs show one upscaling by DLSS per frame during the scene.

## Known limitations

- Replaying key presses drifts by seconds from run to run, so `cell` runs do not
  show the same frames at the same second; the band medians absorb part of that.
- `still` does not exercise streaming, and `cell` only a short walk of it.
- Private bytes exclude section-backed memory (see "Metrics"). A layer's private
  bytes can fall while its working set and commit do not; the baseline quotes all
  three, and Goal 1's memory measure is for the maintainer to decide (private bytes,
  working set, or commit above the pre-launch sample).
- The adapter-wide video memory figure is the whole adapter, saturates at the
  adapter's total, and carries whatever the desktop and other programs hold; it
  is not per process. The per-process figure exists from the runs after the
  counters were added.
- A frame line is the mean of five seconds, so a run has about 35 of them; a band
  can hold few lines, and a band that one side never reaches, or reaches with
  fewer than 3 lines in a run, has no verdict.
- The layers write different logs: only Slim_Shady writes the texture queue room
  line, so the over-budget share exists for it alone; the layers differ in how long
  they take to reach the scene, which is detected, not scheduled.
- The close request made only Smokin exit by itself. For the other three layers
  `bench` terminated the process 15 s after the request, in every run; the record
  is complete by then.
- The free RAM and commit conditions of a run are recorded, and `bench` warns
  below `--warn-free-mb`, but no run is refused or repeated for it. The first
  eight measured runs were made before the pre-launch sample existed, so they have
  no commit rise above the pre-launch charge (see `baseline.md` for what they did
  show: every layer came within 500 MB of the commit limit).
- The driver scripts of the session name the game folder and live outside the
  repository, so the commands below are written with placeholders, not as a script.
- Two runs per side; one title, one scene, one machine.

## Commands

`<bench>` is the session folder, `<game exe>` the title's executable, `<game
folder>` the folder that holds it. The measured process is `victory.exe` for all
four layers (the forks name their executable `victory.exe`; a build of this repository names it `scarturtlett.exe`, and `--process scarturtlett.exe` measures it). Windows PowerShell 5.1 is the only PowerShell used.

The tool, once:

    cargo build --release -p scarturtlett-bench

A fork (LITE, SmokinDoinkV1, VIctory-NVIDIA), from inside its folder:

    cargo build --release --locked -p victory --target-dir <bench>\build-<layer>

Shader translation, once per layer (not for `slim`), with the cache, data and (for
`lite`) game folder in the environment, and for `nvidia` also `VICTORY_HOME`,
`VICTORY_BVH_MISS=1`, `VICTORY_NAN_SCRUB=1` and `VICTORY_EARLY_DEPTH=1`, which its
launcher puts into the translation key:

    victory.exe shaders <game folder>

One run. `<layer command>` is below; a fresh data folder is copied for it first.
A label is used once: `bench` does not replace an existing, non-empty `--out`
unless `--overwrite` is given (a retry gets its own label).

    scarturtlett-bench bench --label <layer>-<route>-<n> --layer <layer> --process victory.exe
        --log-dir <logs>   (or --log-file <file> for lite and smokin)
        --out <bench>\runs\<layer>-<route>\<n>.jsonl
        --seconds 200 (cell) | 190 (still)  --route <route>
        --keys-file <bench>\keys\<label>.txt
        [--steps-file <the recorded walk>]  (cell only)
        [--process-wait <S>] [--attach-any] [--warn-free-mb <MB>]
        -- <layer command>

Layer commands:

- `slim`: `powershell -NoProfile -ExecutionPolicy Bypass -Command "& '<Slim_Shady>\scripts\play-rtx3050-framegen.ps1' -Exe '<game exe>' -Victory '<prebuilt victory.exe>' -CacheRoot '<bench>\cache-slim' -DataDir '<data>' -FrameGen Off -SkipPrecompile -More @{ VICTORY_KEYS_FILE='<keys>' }"`. It has to be `-Command`, not `-File`: the keys file goes through a hashtable.
- `smokin`: `powershell -NoProfile -ExecutionPolicy Bypass -Command "$env:VICTORY_CACHE_DIR='<bench>\cache-smokin'; $env:VICTORY_DATA_DIR='<data>'; & '<Smokin>\scripts\play.ps1' -Exe '<game exe>' -Build release -RuntimeExe '<bench>\build-smokin\release\victory.exe' -Console series-s -Machine laptop -Windowed -SkipShaders -More @{ VICTORY_KEYS_FILE='<keys>'; VICTORY_LOG_FILE='<log>' }"`. The keys file must go through `-More` too: the launcher clears every other `VICTORY_` variable. `-SkipShaders` was added after a helper process caught one run (which the job object now handles: the helper is skipped); the cache is complete, so the launcher would not translate anything either way. Runs before that (warm-ups, `smokin-cell-1`) were made without it. `-Machine laptop` is the profile written for a 16 GB laptop; this PC has 32 GB.
- `lite`: the launcher `Play-4GB-VRAM.cmd`, unchanged, copied into `<bench>\launch-lite` next to a `target` junction that points at `<bench>\build-lite`, so that it finds its runner there instead of building one in the fork's folder; run as `cmd /c "<copy> 2> <log> < NUL"` with `VICTORY_GAME_DIR=<game folder>`, `VICTORY_CACHE_DIR`, `VICTORY_DATA_DIR` set, `VICTORY_LOG=info` (the launcher's own default, `warn`, hides the frame lines) and `NO_COLOR=1` (no escape codes in the log).
- `nvidia`: `victory.exe play <game exe> --series-s --dlss performance --no-framegen-ready --fps 30 --set VICTORY_KEYS_FILE=<keys>`, called directly instead of through its launcher scripts, with `VICTORY_HOME=<bench>\home-nvidia`, `VICTORY_CACHE_DIR`, `VICTORY_DATA_DIR` and `VICTORY_STREAMLINE_DIR` set and empty standard input. The keys file goes through `--set` because `play` clears every `VICTORY_` variable that is not a path.

The warm-up of a layer is the same command with `--seconds 190 --route still` and the
label `warmup-<layer>-<n>`, written to `<bench>\warmup\<layer>\<n>.jsonl`; then:

    scarturtlett-bench report --check-warm <bench>\warmup\<layer>

The runs of a folder, with every figure of a baseline row (the video memory budget
of the adapter is given for the share of samples above it):

    scarturtlett-bench report --runs <bench>\runs\<layer>-<route> --vram-budget-mb 5233

Report of two sides:

    scarturtlett-bench report --a <bench>\runs\<a> --b <bench>\runs\<b> --a-name <a> --b-name <b>

The recorded walk is a file of `<seconds after the scene starts>:<key line>` items
(`W 4.47` holds W for 4.47 s), written down once from a human play of the first
cell; `bench` sorts the steps by time.
