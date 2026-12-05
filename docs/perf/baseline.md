# Baseline: four layers on the reference PC

Measured on 29 November 2026, on one PC, with one title, on one scene route,
**two runs per side**. How the runs were made is in `docs/perf/method.md`; this
page holds the numbers and says what they do and do not show. Layer names are
those of the public repositories (Slim_Shady, VIctory-LITE, SmokinDoinkV1,
VIctory-NVIDIA). The title's executable is written `<game exe>` and no
game-derived value is recorded here.

**This page was corrected after the final review of M0 and M1.** The eight run
records are the ones that were measured; the tables below were regenerated from
them with the fixed tool (`scarturtlett-bench report --runs` and `report --a --b`, at
commit `b565d97`), which adds what the first version could not show: frame-line
counts per band, working set, system commit and its headroom, the share of room
lines that said "no room", and the pipelines being made. The frame times, the
private bytes and the video memory medians are the same as before; two cells
differ by 0.1 ms in the last digit (the earlier script rounded the median of an
even number of frame lines differently). The statements about video memory,
about private bytes and about the state of the machine were wrong or missing and
are rewritten (points 3, 10 and 11).

## Read this first

These are the facts that limit every comparison below. None of them is
softened further down.

1. **The layers did not render the same picture.** Slim_Shady and VIctory-NVIDIA
   both ran DLSS Super Resolution in performance mode, but VIctory-NVIDIA asked
   for a 540p scene inside a 1920x1080 picture and Slim_Shady does not log its
   scene size, so even those two are not known to render the same number of
   pixels. VIctory-LITE and SmokinDoinkV1 ran the title's own upscaler at a
   render scale of 0.5 of 1920x1080; SmokinDoinkV1 also has a 3840x2160
   interface plane, and its own loader note says a scale below 2/3 can leave the
   render size at 1280x720 (not verified). Frame cap: 30 fps for Slim_Shady and
   VIctory-NVIDIA, none set for the other two. **Frame-time differences between
   layers are therefore not attributable to the memory or submission code
   alone**: upscaler, render size and interface plane differ as well. (The frame
   cap cannot explain a difference by itself, because every median measured here
   is above its 33 ms interval.)
2. **Only one layer logs the budget "room" line.** Slim_Shady writes the texture
   queue room line, so the "over-budget share" exists for it alone. For the
   other three layers the table shows a dash.
3. **The video memory figure is the whole adapter, dedicated memory only, and it
   saturates.** It comes from `nvidia-smi` once a second and counts every process
   (the desktop included). It cannot exceed the card's total of 6144 MB, and a
   demand above that goes to shared system memory, which `nvidia-smi` does not
   report. Slim_Shady (median 5895) and VIctory-NVIDIA (5901) both sit at about
   96% of the total, with samples up to 5971 MB (Slim_Shady) and 5952 MB (VIctory-NVIDIA), so their "no
   difference" in video memory is a ceiling effect, not a finding: a layer that
   needed 8 GB would read the same. What the run records show of the rest of the
   adapter: near the end of `slim-cell-1` the layer's own room line reports 5774
   MB in use (at 266.6 s) while `nvidia-smi` reads 5958 MB at 266.9 s, so what
   the other processes hold is about 0.18 GB at that moment, not the 0.8 GB that
   the first version of this page assumed (under pressure Windows squeezes the
   other processes, so an idle figure cannot be subtracted). And the budget is
   not a constant: the room lines of the two Slim_Shady runs print budgets
   between 4946 and 5233 MB (5233 only on the lines before the scene started), so
   a comparison of every `nvidia-smi` sample with a fixed 5233 MB says only that
   the adapter held more than that. The per-process figure that the spec asks for
   (video memory held by the process against its budget) was not recorded in these
   runs; the tool can record it now (see `method.md`).
4. **Two runs per side.** A verdict of "better" means only that the min-max
   ranges of the two runs on each side did not overlap. It is not a significance
   test, and two runs cannot show how wide a layer's real spread is. "No
   difference" means the ranges overlapped, not that the layers are equal.
5. **One layer missed the warm-cache criterion in one run.**
   `smokin-cell-2` still had pipelines being made after the scene started
   (median 14, maximum 243); the run is kept and flagged, not repeated.
6. **VIctory-LITE was measured on a different route.** It reads no key file, so
   it ran `still` (it never walks) while the other three ran `cell`. Its
   comparison with `slim-cell` is indicative only, and only memory, video
   memory and the bands both sides populate mean anything; the tool now prints
   that warning in the report itself.
7. **Three first attempts failed** and were repeated once each (see "Failed first
   attempts"). The repeats are the runs in the tables, labelled `-retry` in the
   run records.
8. **The frame lines are few.** Each is the mean of five seconds, a run has 34 to
   39 of them, and the bands above 6.5k draws hold at most two lines in any run.
   Those bands have no verdict. The
   tool now requires at least 3 frame lines in a band in a run for that run to
   count towards the band's verdict and prints the counts (`n=`); none of the
   verdicts below changed.
9. One title, one scene, one machine.
10. **Private bytes are not the footprint.** "Private MB, peak" is the process's
    private bytes: memory committed for that process alone. Memory mapped from
    shared sections (which is how aliased console memory is normally mapped, and
    how a memory mirror would be mapped) is not in it; it is in the working set and
    in the system commit. At their peaks the working set is larger than the
    private bytes by 1658 MB for Slim_Shady, 1589 MB for VIctory-NVIDIA, 4148 MB
    for SmokinDoinkV1 and 5664 MB for VIctory-LITE (medians of the two runs). So
    the lower "private" figures of SmokinDoinkV1 and VIctory-LITE partly measure
    where the memory is booked: on the working set VIctory-LITE is above
    Slim_Shady (23431 against 22739 MB), and SmokinDoinkV1 is 8% below it, not
    21%. A layer could also meet Goal 1's "private memory below 19.4 GB" by moving
    memory into sections. Which measure Goal 1 should use (private bytes, working
    set, or commit above the pre-launch sample) is a decision for the maintainer. The
    system commit of the whole machine, which includes both, is in the tables.
11. **The machine was almost out of memory in every run, and not equally.** Every
    layer's run came within 500 MB of the system commit limit at its closest
    (267 to 497 MB of headroom), and the commit charge at the start of the scene
    was already at 350 to 1811 MB of the limit; the limit itself grew during
    seven of the eight runs, by 1029 to 3108 MB, which is Windows extending the
    page file. The two reference layers also ran with the least free RAM: the
    minimum was 560 and 592 MB for Slim_Shady and 318 and 388 MB for
    VIctory-NVIDIA, against 2766 and 3476 MB for SmokinDoinkV1 and 1021 and 1032
    MB for VIctory-LITE. In `nvidia-cell-1` the private bytes were above the
    working set in 23 of the one-second samples (for example 20883 against 20688
    MB), which is private pages having been paged out; no other run has such a
    sample. So **the frame times of the layers include paging to different
    degrees, the layers were not measured under the same memory conditions**, and
    the 25 GB or so of commit charge that was not private memory of the measured
    process (45734 MB charged against 20228 MB of private bytes in the first
    sample of `slim-cell-1`) belonged to something else on the machine (other
    processes, or the process's own sections); without a sample from before the
    launch (these runs have none) its owner is unknown. The tool takes that sample
    from now on and warns when a run starts short of memory.

## Reference hardware and tools

| Item | Value |
|---|---|
| Machine | laptop |
| CPU | 13th Gen Intel Core i5-13450HX |
| RAM | 31.7 GB reported by Windows (32 GB installed) |
| GPU | NVIDIA GeForce RTX 3050 6GB Laptop GPU, driver 610.88, 6144 MiB; also an Intel UHD Graphics adapter |
| OS | Windows 11 Pro, build 26200 |
| Tool | the runs were recorded with `scarturtlett-bench bench` at commit `317c87f` (two complete runs per side are enough to compare); the tables were regenerated with `scarturtlett-bench report` at commit `b565d97` |

### Adapter probe (`scarturtlett-bench probe`)

```
# GPU adapters

## NVIDIA GeForce RTX 3050 6GB Laptop GPU

- Vendor ID: 0x10DE
- Dedicated video memory: 6001 MB
- Local memory: budget 5233 MB, in use by this process 0 MB
- Non-local memory: budget 15458 MB
- Unified memory (UMA): no
- GPU upload heap: yes
- Tiled resources tier: 4
- Mesh shaders: yes
- Highest shader model: 6.8

## Intel(R) UHD Graphics

- Vendor ID: 0x8086
- Dedicated video memory: 128 MB
- Local memory: budget 15458 MB, in use by this process 0 MB
- Non-local memory: budget 0 MB
- Unified memory (UMA): yes
- GPU upload heap: yes
- Tiled resources tier: 4
- Mesh shaders: no
- Highest shader model: 6.7
```

("In use" is the probe process's own usage, which is about 0 for a program that
only asks; the first version of the probe printed it without saying so. The
budget is what Windows offered at that moment: during the runs it moved between
4946 and 5233 MB, see point 3.)

The adapter reports GPU upload heap support: **yes**. Nothing was measured with
it; the layers were not asked to use it, and this page says nothing about what
it would change.

## What was measured

| Layer (folder label) | Route | Runs | Notes |
|---|---|---|---|
| Slim_Shady (`slim`) | `cell` | 2 | prebuilt release, copy of the maintainer's shader cache |
| VIctory-NVIDIA (`nvidia`) | `cell` | 2 | built from the tree with `--locked` |
| SmokinDoinkV1 (`smokin`) | `cell` | 2 | `-Machine laptop`, built with `--locked` |
| VIctory-LITE (`lite`) | `still` | 2 | built with `--locked`; launcher run from a copy |

`cell` is a recorded walk (the first 95 s or so standing still, then walking),
measured for 200 s; `still` has no key presses and is measured for 190 s. One
`slim-still` run also exists and is not used anywhere in this page. The runs were
alternated (`slim, smokin, nvidia`, twice), 30 s apart, one game process at a
time, with an isolated cache, data folder and (for VIctory-NVIDIA) home folder
under the bench folder. Every layer was warmed first with discarded 190 s `still`
runs (see "Warm cache").

### Every run

The output of `scarturtlett-bench report --runs <bench>\runs\<layer>-<route>
--vram-budget-mb 5233` for the four folders, split in two tables to fit the page
(the cells are the tool's, unchanged). Values are over the samples after the scene
started. "Frame ms" is the median of all frame lines of the run, whatever their
draw count. "Adapter samples above 5233 MB" is the share of the one-second
`nvidia-smi` samples above that figure: whole adapter, see point 3, and the
budget moved. "Free RAM" is the system's available physical memory, minimum over
the run; "commit headroom" is the commit limit minus the commit charge, minimum
over the run. "Room lines over budget / saying no room" are the layer's own
figures: the share of room lines whose in-use figure is above the budget printed
on the same line, and the share that said "no room". Two columns of the tool's
table are left out because they are empty for these runs: the commit rise above
the pre-launch sample (no run has one) and the per-process video memory (not
recorded yet). `-retry` is the repeat of a failed first attempt.

|  Run  | Route | Scene starts at (s) | Frame lines | Lines per band (1–3k / 3–4.5k / 4.5–6.5k / 6.5–9k / 9k+) | being_made median / max | Warm | Frame ms, median of all |
|---|---|---|---|---|---|---|---|
| slim-cell-1 | cell | 69.9 | 38 | 6 / 7 / 25 / 0 / 0 | 0 / 0 | yes | 105.1 |
| slim-cell-2 | cell | 70.1 | 39 | 4 / 9 / 24 / 2 / 0 | 0 / 0 | yes | 93.6 |
| nvidia-cell-1 | cell | 60.5 | 39 | 5 / 9 / 24 / 1 / 0 | 0 / 125 | yes | 78.4 |
| nvidia-cell-2 | cell | 59.4 | 39 | 7 / 5 / 26 / 1 / 0 | 0 / 1 | yes | 79.9 |
| smokin-cell-1-retry | cell | 82.3 | 34 | 3 / 9 / 20 / 1 / 0 | 0 / 294 | yes | 364.9 |
| smokin-cell-2-retry | cell | 102.9 | 34 | 10 / 3 / 19 / 1 / 1 | 14 / 243 | no | 374.5 |
| lite-still-1 | still | 91.4 | 36 | 6 / 15 / 15 / 0 / 0 | 0 / 2 | yes | 113.2 |
| lite-still-2-retry | still | 59.8 | 36 | 6 / 16 / 14 / 0 / 0 | 0 / 0 | yes | 131.4 |

| Run | Private MB, peak (private bytes only) | Working set MB, peak | Commit used / limit at scene start (MB) | System commit MB, peak | Commit headroom MB, min | Free RAM MB, min | Adapter-wide dedicated VRAM MB, median | Adapter samples above 5233 MB | GPU util %, median | Dropped draws per frame, median | Room lines over budget / saying no room | Textures waiting, median |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| slim-cell-1 | 21088 | 22596 | 45734 / 46584 | 46493 | 497 | 560 | 5909 | 100.0% | 100 | 300.5 | 100.0% / 32.4% | 6534 |
| slim-cell-2 | 21074 | 22881 | 45736 / 46585 | 46580 | 285 | 592 | 5880 | 100.0% | 100 | 309 | 100.0% / 31.6% | 4448 |
| nvidia-cell-1 | 21787 | 23493 | 44458 / 44808 | 46937 | 267 | 318 | 5922 | 100.0% | 99 | 308 | – | 16706 |
| nvidia-cell-2 | 21700 | 23173 | 44898 / 45563 | 47053 | 338 | 388 | 5880 | 100.0% | 99 | 311 | – | 17453 |
| smokin-cell-1-retry | 17303 | 20829 | 40659 / 42470 | 42687 | 291 | 3476 | 5303 | 73.5% | 94 | 301.5 | – | 29598 |
| smokin-cell-2-retry | 16059 | 20828 | 41365 / 42453 | 42202 | 369 | 2766 | 5038 | 0.0% | 83 | 322 | – | 28065 |
| lite-still-1 | 17577 | 23105 | 42242 / 43492 | 43037 | 455 | 1021 | 5339 | 76.2% | 100 | 349.5 | – | 11683 |
| lite-still-2-retry | 17957 | 23756 | 40857 / 41418 | 43303 | 331 | 1032 | 5281 | 70.5% | 100 | 352.5 | – | 10715 |

## Per layer: absolute values

Median of the two runs, with the min-max of the two runs in brackets. A dash is
a band that no run populated enough to have a median (6.5k and above: see point
8). Frame lines per band, runs 1 and 2: Slim_Shady 6/4, 7/9, 25/24, 0/2;
VIctory-NVIDIA 5/7, 9/5, 24/26, 1/1; SmokinDoinkV1 3/10, 9/3, 20/19, 1/1 (and
1 line at 9k+ in run 2); VIctory-LITE 6/6, 15/16, 15/14, 0/0 (bands in the order
of the table).

| Metric | Slim_Shady (cell) | VIctory-NVIDIA (cell) | SmokinDoinkV1 (cell) | VIctory-LITE (still) |
|---|---|---|---|---|
| Frame ms, 1-3k draws | 78.0 (73.8-82.2) | 62.8 (61.2-64.4) | 531.9 (524.9-539.0) | 241.8 (103.9-379.7) |
| Frame ms, 3-4.5k draws | 92.7 (91.6-93.7) | 73.4 (73.1-73.8) | 546.5 (532.9-560.1) | 121.2 (111.2-131.2) |
| Frame ms, 4.5-6.5k draws | 100.8 (94.8-106.9) | 83.8 (83.3-84.2) | 316.6 (311.2-322.0) | 123.1 (114.1-132.2) |
| Frame ms, 6.5-9k draws | 105.4 (one run, 2 lines) | 91.2 (88.7-93.8, 1 line per run) | 2519.1 (626.6-4411.5, 1 line per run) | - |
| Frame ms, 9k+ draws | - | - | 2359.6 (one run, 1 line) | - |
| Private memory (private bytes only), peak, MB | 21081 (21074-21088) | 21744 (21700-21787) | 16681 (16059-17303) | 17767 (17577-17957) |
| Working set, peak, MB | 22739 (22596-22881) | 23333 (23173-23493) | 20829 (20828-20829) | 23431 (23105-23756) |
| System commit of the machine, peak, MB | 46537 (46493-46580) | 46995 (46937-47053) | 42445 (42202-42687) | 43170 (43037-43303) |
| Commit headroom, minimum, MB (run 1, run 2) | 497, 285 | 267, 338 | 291, 369 | 455, 331 |
| Free RAM, minimum, MB (run 1, run 2) | 560, 592 | 318, 388 | 3476, 2766 | 1021, 1032 |
| Adapter-wide dedicated VRAM, median, MB (not per process; total 6144) | 5895 (5880-5909) | 5901 (5880-5922) | 5171 (5038-5303) | 5310 (5281-5339) |
| Adapter samples above 5233 MB | 100% (both runs) | 100% (both runs) | 73.5% and 0% | 76.2% and 70.5% |
| Room lines over budget (in use above the budget of the same line) | 100% (both runs) | not logged | not logged | not logged |
| Room lines that said "no room" | 32.4% and 31.6% | not logged | not logged | not logged |
| Dropped draws per frame, median | 304.8 (300.5-309.0) | 309.5 (308.0-311.0) | 311.8 (301.5-322.0) | 351.0 (349.5-352.5) |
| Textures waiting, median | 5491 (4448-6534) | 17080 (16706-17453) | 28832 (28065-29598) | 11199 (10715-11683) |

Draw bands: a frame line is in 1-3k if it draws 1000 to 2999 times, and so on;
frame lines below 1000 draws are in no band. "Free RAM" medians, which the first
version of this page quoted, are not kept: the tool reports the minimum, which is
what shows paging.

## Comparison tables (`scarturtlett-bench report`, side A is always `slim-cell`)

The tables are the output of `scarturtlett-bench report --a runs/slim-cell --b
runs/<other>` on the run records, unchanged (regenerated after the review fixes;
the earlier version had nine rows, these have fourteen and the frame-line counts).
"A better" and "B better" follow the two-run rule of point 4; "insufficient data"
means a side had fewer than two runs with a value that counts (for a band, a run
needs at least 3 frame lines). `n=` is the number of frame lines behind each run's
band value.

### slim-cell vs nvidia-cell

Runs: A 2 complete · B 2 complete

| Metric | A median (min–max) | B median (min–max) | Verdict |
|---|---|---|---|
| frame ms, 1–3k draws | 78.0 (73.8–82.2) n=6+4 | 62.8 (61.2–64.4) n=5+7 | B better |
| frame ms, 3–4.5k draws | 92.7 (91.6–93.7) n=7+9 | 73.4 (73.1–73.8) n=9+5 | B better |
| frame ms, 4.5–6.5k draws | 100.8 (94.8–106.9) n=25+24 | 83.8 (83.3–84.2) n=24+26 | B better |
| frame ms, 6.5–9k draws | 105.4 (105.4–105.4) n=2 | 91.2 (88.7–93.8) n=1+1 | insufficient data |
| frame ms, 9k+ draws | – | – | insufficient data |
| private MB, peak (private bytes only) | 21081 (21074–21088) | 21744 (21700–21787) | A better |
| working set MB, peak | 22739 (22596–22881) | 23333 (23173–23493) | A better |
| system commit MB, peak | 46537 (46493–46580) | 46995 (46937–47053) | A better |
| system commit above pre-launch MB, peak | – | – | insufficient data |
| adapter-wide dedicated VRAM, MB — not per process, median | 5895 (5880–5909) | 5901 (5880–5922) | no difference |
| process dedicated VRAM, MB, median | – | – | insufficient data |
| over-budget share of room lines | 100.0% (100.0%–100.0%) | – | insufficient data |
| textures waiting, median | 5491 (4448–6534) | 17080 (16706–17453) | A better |
| dropped draws per frame, median | 304.8 (300.5–309.0) | 309.5 (308.0–311.0) | no difference |

`n=` is the number of frame lines behind each run's band value, one number per run. A run with fewer than 3 lines in a band is shown but does not count towards its verdict.

### slim-cell vs smokin-cell

Runs: A 2 complete · B 2 complete

| Metric | A median (min–max) | B median (min–max) | Verdict |
|---|---|---|---|
| frame ms, 1–3k draws | 78.0 (73.8–82.2) n=6+4 | 531.9 (524.9–539.0) n=3+10 | A better |
| frame ms, 3–4.5k draws | 92.7 (91.6–93.7) n=7+9 | 546.5 (532.9–560.1) n=9+3 | A better |
| frame ms, 4.5–6.5k draws | 100.8 (94.8–106.9) n=25+24 | 316.6 (311.2–322.0) n=20+19 | A better |
| frame ms, 6.5–9k draws | 105.4 (105.4–105.4) n=2 | 2519.1 (626.6–4411.5) n=1+1 | insufficient data |
| frame ms, 9k+ draws | – | 2359.6 (2359.6–2359.6) n=1 | insufficient data |
| private MB, peak (private bytes only) | 21081 (21074–21088) | 16681 (16059–17303) | B better |
| working set MB, peak | 22739 (22596–22881) | 20829 (20828–20829) | B better |
| system commit MB, peak | 46537 (46493–46580) | 42445 (42202–42687) | B better |
| system commit above pre-launch MB, peak | – | – | insufficient data |
| adapter-wide dedicated VRAM, MB — not per process, median | 5895 (5880–5909) | 5171 (5038–5303) | B better |
| process dedicated VRAM, MB, median | – | – | insufficient data |
| over-budget share of room lines | 100.0% (100.0%–100.0%) | – | insufficient data |
| textures waiting, median | 5491 (4448–6534) | 28832 (28065–29598) | A better |
| dropped draws per frame, median | 304.8 (300.5–309.0) | 311.8 (301.5–322.0) | no difference |

`n=` is the number of frame lines behind each run's band value, one number per run. A run with fewer than 3 lines in a band is shown but does not count towards its verdict.

### slim-cell vs lite-still

Runs: A 2 complete · B 2 complete

**Routes differ (A: cell, B: still): frame-time rows are indicative only.**

| Metric | A median (min–max) | B median (min–max) | Verdict |
|---|---|---|---|
| frame ms, 1–3k draws | 78.0 (73.8–82.2) n=6+4 | 241.8 (103.9–379.7) n=6+6 | A better |
| frame ms, 3–4.5k draws | 92.7 (91.6–93.7) n=7+9 | 121.2 (111.2–131.2) n=15+16 | A better |
| frame ms, 4.5–6.5k draws | 100.8 (94.8–106.9) n=25+24 | 123.1 (114.1–132.2) n=15+14 | A better |
| frame ms, 6.5–9k draws | 105.4 (105.4–105.4) n=2 | – | insufficient data |
| frame ms, 9k+ draws | – | – | insufficient data |
| private MB, peak (private bytes only) | 21081 (21074–21088) | 17767 (17577–17957) | B better |
| working set MB, peak | 22739 (22596–22881) | 23431 (23105–23756) | A better |
| system commit MB, peak | 46537 (46493–46580) | 43170 (43037–43303) | B better |
| system commit above pre-launch MB, peak | – | – | insufficient data |
| adapter-wide dedicated VRAM, MB — not per process, median | 5895 (5880–5909) | 5310 (5281–5339) | B better |
| process dedicated VRAM, MB, median | – | – | insufficient data |
| over-budget share of room lines | 100.0% (100.0%–100.0%) | – | insufficient data |
| textures waiting, median | 5491 (4448–6534) | 11199 (10715–11683) | A better |
| dropped draws per frame, median | 304.8 (300.5–309.0) | 351.0 (349.5–352.5) | A better |

`n=` is the number of frame lines behind each run's band value, one number per run. A run with fewer than 3 lines in a band is shown but does not count towards its verdict.

### What the tables say, and only that

- **VIctory-NVIDIA against Slim_Shady:** frame time lower by 15.2 ms (-19%) in
  1-3k, 19.3 ms (-21%) in 3-4.5k and 17.0 ms (-17%) in 4.5-6.5k, with the two
  runs of each side not overlapping. Private bytes peak higher by 663 MB (+3%),
  working set by 594 MB (+2.6%) and system commit by 458 MB (+1.0%). Video memory
  (whole adapter) equal within the spread, both at the ceiling (point 3).
  Textures waiting 3.1 times as many. Slim_Shady's own spread in those bands is 2
  to 12 ms; the gap is larger than that, but see point 1 for what it cannot be
  attributed to, and point 11: the two ran with the least free RAM.
- **SmokinDoinkV1 against Slim_Shady:** private bytes peak lower by 4400 MB
  (-21%), but working set lower by 1910 MB (-8.4%) and system commit by 4092 MB
  (-8.8%); video memory (whole adapter) lower by 724 MB (-12%); frame time 3.1 to
  6.8 times higher (316.6 to 546.5 ms, about 2 to 3 frames a second) and 5.3 times
  as many textures waiting. The data cannot tell whether the lower memory is the
  layer's memory management or simply textures that had not been loaded yet, and
  its picture differs (point 1). Most of the gap in private bytes is memory that
  the layer holds outside them (point 10).
- **VIctory-LITE against Slim_Shady (different routes):** private bytes peak
  lower by 3314 MB (-16%), **but working set higher by 692 MB (+3.0%)**, system
  commit lower by 3367 MB (-7.2%), video memory (whole adapter) lower by 585 MB
  (-10%); frame time 22% to 210% higher in the three bands both populate. The
  private-bytes advantage does not show in the working set (point 10). LITE also
  caps textures at 512 px, which is a setting and not a measurement of code.
- Both layers that show a lower video memory than Slim_Shady (SmokinDoinkV1,
  VIctory-LITE) are also the two with the title's own upscaler at render scale
  0.5 and no frame cap.
- Slim_Shady and VIctory-NVIDIA sit above 5233 MB in every one-second sample
  (whole adapter) and at about 96% of the card's total: the card is full, and by
  how much it is over cannot be told from this figure (point 3). Slim_Shady's own
  room line says the in-use figure is above its budget in every report of both
  runs, and says "no room" in about a third of them (32.4% and 31.6%).
- Every layer, in every run, dropped about 300 to 350 draws per frame for lack of
  a host pipeline (medians 304.8, 309.5, 311.8 and 351.0). The tool now carries
  the figure so that a layer that drops more can be told apart; nothing here
  does.

## Settings that differ between the layers

| Layer | Upscaler | Scene size asked for | Frame cap | Where it was read |
|---|---|---|---|---|
| Slim_Shady | DLSS Super Resolution, performance | not logged | 30 | `# console=series-s ... switches:` line of its log |
| VIctory-NVIDIA | DLSS Super Resolution, performance | 540p in a 1920x1080 picture | 30 | same line |
| VIctory-LITE | the title's own upscaler | render scale 0.5 of 1920x1080 | none set | its launcher; loader lines in its log |
| SmokinDoinkV1 | the title's own upscaler (kind 6) | render scale 0.5 of 1920x1080 plus a 3840x2160 interface plane; may be 1280x720 (not verified) | none set | loader lines in its log |

Also visible in the launchers and not equalised: SmokinDoinkV1's `-Machine
laptop` profile is written for a 16 GB laptop and caps the working set from the
RAM size (this PC has 32 GB); VIctory-LITE caps textures at 512 px; the memory
and streaming switches differ per fork. VIctory-LITE and SmokinDoinkV1 write no
`switches:` line, so their run headers carry none. The shader cache of VIctory-NVIDIA was
translated with the three switches that go into its translation key set as its launcher sets them, and the layer
used the DLSS files that already sit beside the Slim_Shady build (nothing was
downloaded). All four ran the Series S profile with frame generation off.

## Warm cache

Criterion (from `method.md`): the median of `being_made` after the scene starts is
0 in a run that follows the first one, at most three warm-ups. All four layers met
it at the second warm-up. The table is the output of `scarturtlett-bench report
--check-warm` on the two warm-up runs of each layer (it prints "Warm: yes" for all
four).

| Layer | Warm-up 1: median / max being_made | Warm-up 2: median / max | Met |
|---|---|---|---|
| Slim_Shady | 0 / 0 | 0 / 0 | yes |
| VIctory-LITE | 0 / 403 | 0 / 0 | yes |
| SmokinDoinkV1 | 105.5 / 756 | 0 / 109 | yes |
| VIctory-NVIDIA | 0 / 537 | 0 / 4 | yes |

The measured runs report their own median: all 0 except **`smokin-cell-2` (median
14, maximum 243)**, which is kept and flagged (`Warm: no` in the run table above).
A run that makes pipelines while it is measured measures part of the compiler;
for that run the SmokinDoinkV1 numbers carry that.

## Failed first attempts

Three runs ended incomplete and were repeated once. The repeat is the run in the
tables; the incomplete attempt is kept on record.

| Attempt | Why it failed |
|---|---|
| `smokin-cell-1`, attempt 1 | The process exited early: the title crashed after about 60 s, before the scene. The layer wrote a crash dump and blocked its upload. |
| `lite-still-2`, attempt 1 | The scene never started in 420 s: the title stayed at its start screen (11 draws per frame) and `bench` cannot press a key for this layer. VIctory-LITE cannot be measured fully unattended; one repeat was enough. |
| `smokin-cell-2`, attempt 1 | A tool bug: `bench` attached to the short `victory.exe config` helper that the launcher starts first, and recorded `process exited early` while the game itself kept running unmeasured (stopped by hand). The repeat used `-SkipShaders`. The tool now measures only processes that the command started, in a job object, and follows a helper to the real process (see `method.md`). |

No run failed twice. `bench` terminated the process 15 s after the close request
in every Slim_Shady, VIctory-LITE and VIctory-NVIDIA run (the record was
complete by then); only SmokinDoinkV1 exited on its own.

## What could not be measured

- `still` for SmokinDoinkV1 and VIctory-NVIDIA, and a second `still` for Slim_Shady:
  not run, by the maintainer's decision (time). The plan's original three tables were
  replaced by the three above.
- `cell` for VIctory-LITE: impossible, it does not read the key file.
- The scene size of Slim_Shady, and (probably) SmokinDoinkV1: not in any log.
- The over-budget share for VIctory-LITE, SmokinDoinkV1 and VIctory-NVIDIA: they
  write no room line.
- Video memory per process, and the commit rise above a pre-launch sample: these
  eight runs predate both. A new set of runs, with the tool as it is now, would have
  them.
- Frame time above 6.5k draws: reached in at most two lines per run.
- Anything about GPU upload heaps in use, frame generation, a second title or a
  second scene.

## Tile-mapping probe (spec section 5.6)

Command: `scarturtlett probe tiles` (defaults: 1000 repeats, 16 windows), commit
`62de9b4`, on the RTX 3050 6GB Laptop GPU, run twice; the medians of the two runs
agree to within 9 us on every row, and to within 3.5 us on every row but one.
The device was never removed or reset. Times below are microseconds.

| Question | Answer |
|---|---|
| GPU virtual address bits, per resource / per process | 40 / 40 (1 TiB each) |
| Tiled resources tier | 4 |
| Reserved buffers of 4 GiB created | 16 of 16 (64 GiB reserved); no failure; more than 16 was not tried |
| Shared tiles: one heap tile mapped at two offsets, pattern written through one, read through the other | match, 16384 of 16384 words, by compute shader (UAV) and by copy |
| Tiles from a system-memory heap (custom heap, pool L0, write-back), 2 MiB region | accepted; 524288 of 524288 words match by copy and by compute shader |
| Device removed | no |

`UpdateTileMappings`, median (min / p95 / max). "Call" is the
call alone, issued back to back; "call + fence" adds `Signal` and the wait.
Each call remapped the range to the next slot of a heap made for the purpose
(replacing the previous mapping); no null-heap unmap was timed. The count of
slots is the heap size divided by the range, capped so the heap stayed at or
under 512 MiB, and the calls cycled through them (all 1000 calls were made in
every row). A `Signal` and wait with no mapping call at all took 1.5 us (direct)
and 1.6 us (copy).

| Range | Queue | Call | Call + fence | Heap slots |
|---|---|---|---|---|
| 64 KiB | direct | 106.6 (36.9 / 128.2 / 537.8) | 112.5 (102.1 / 137.6 / 208.9) | 1000 |
| 64 KiB | copy | 77.6 (31.3 / 85.4 / 124.7) | 112.7 (102.4 / 131.1 / 196.8) | 1000 |
| 2 MiB | direct | 110.6 (37.0 / 124.1 / 166.5) | 111.5 (106.6 / 125.6 / 560.1) | 256 |
| 2 MiB | copy | 78.0 (31.3 / 93.1 / 274.8) | 112.1 (103.4 / 128.8 / 192.0) | 256 |
| 64 MiB | direct | 103.6 (98.4 / 108.7 / 162.5) | 186.1 (177.6 / 240.2 / 621.2) | 8 |
| 64 MiB | copy | 100.7 (98.5 / 104.4 / 126.9) | 184.1 (177.6 / 202.6 / 255.8) | 8 |

Remapping a 2 MiB region between a video-memory heap and the system-memory heap
(direct queue, 100 calls in each direction, median with min / p95 / max):

| Direction | Call | Call + fence |
|---|---|---|
| video memory to system memory | 41.4 (12.5 / 306.9 / 347.1) | 328.3 (292.5 / 347.9 / 393.2) |
| system memory to video memory | 68.0 (38.9 / 254.7 / 392.0) | 121.8 (114.7 / 155.8 / 203.0) |

What the numbers show:

- Address space and creation are not the obstacle: 16 windows of 4 GiB were
  created, and 40 bits is room for 256 of them if nothing else used the space.
- One mapping update completes in about 0.11 ms from issue to fence for a 64 KiB or
  a 2 MiB range, whichever queue, and about 0.185 ms for 64 MiB. The cost hardly
  moves between 64 KiB and 2 MiB, so the 2 MiB step the spec plans costs about
  the same per call as a single 64 KiB tile.
- The call alone, when issued back to back, ranges from about 0.03 ms (minimum)
  to about 0.11 ms (median, direct queue) and about 0.08 ms (copy queue). The
  median approaching the fenced time is consistent with the calls waiting for
  the earlier updates to finish; this was not separated further.
- Aliases as shared tiles work, through a shader and through a copy, with the
  offsets 1.9 GiB apart.
- Tiles backed by system memory are accepted and hold data. Moving a region from
  video memory to system memory took about 0.33 ms with the fence and the other
  way about 0.12 ms.

What it implies for section 5.6 of the spec, strictly from these numbers: the
four things the probe was meant to settle (cost of `UpdateTileMappings` at
64 KiB / 2 MiB / 64 MiB, shared tiles, system-memory tiles, address-space
limits) all came out **viable on this driver and this GPU**: nothing failed,
nothing was removed, and no cost is large in itself. The fallback the spec's
table names (committed VRAM buffers under a budget, aliases back to a page
table) is not triggered by this probe. What the probe does **not** decide, and
is therefore **unknown**:

- how many mapping updates a real frame needs, and whether several regions can be
  batched into one call (one region per call was timed); at about 0.11 ms each,
  ten updates awaited one after the other would cost about 1.1 ms, which is
  arithmetic on these numbers and not a measurement;
- how fast shaders read through tiles compared with a committed buffer, and how
  fast they read tiles in system memory over the bus (only correctness and remap
  cost were measured);
- behaviour with video memory nearly full (the probe stays under 1 GiB);
- other GPUs: the Intel adapter reports the same tier and was not probed.


## Tool notes found during the baseline

- `bench` attached to the first `victory.exe` in the process list; a launcher that
  starts a helper of the same image could be caught (once in 20 invocations),
  and a process of the image that the maintainer started by hand while a run waited
  could be measured and terminated. **Fixed after the review**: the command runs
  in a job object and only processes in it are measured; see `method.md`.
- `bench` needed a `--log-file` option to follow VIctory-LITE and SmokinDoinkV1,
  which do not write `play-<date>-<pid>.log`; it was added in commit `0832d03`.
- `report` prints the over-budget share and the textures waiting only where a layer
  logs them.
