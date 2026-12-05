# Reference layer memory switches (experiment E1)

Measured on 29 November 2026 between 20:42 and 21:37 local time, on the reference PC of `docs/perf/baseline.md`, with the
`scarturtlett` tool of that session (job object, background GPU sampling, per-process dedicated VRAM). Layer: the VIctory-NVIDIA
tree, the build used in the baseline (`nvidia`); route `cell`; **two complete runs per variant**; one title, one scene.

## Hypothesis

The reference layer fills the card past its budget (baseline: whole-adapter VRAM 5880 to 5922 MB against a 5233 MB budget,
about 17 000 textures waiting). Four switches, each set on top of the baseline start, were read in
`crates/victory-gpu/src` and expected to move that:

| Variant | Switch | Expected effect on memory |
|---|---|---|
| `bar` | `VICTORY_WINDOWS_BAR_MB=512` | title-memory "windows" in a GPU upload heap, up to 512 MB (a tenth of the budget), only while the card is under 80 % of its budget. Meant for GPU time (the source comment: 26 against 29 ms of card time in a captured frame); it spends card memory. Expected: no memory gain |
| `levels` | `VICTORY_LEVELS_ON_DEMAND=1` | host copies of title textures as reserved resources with tiles given level by level; the layer's notes count 2.2 to 3.1 GB of copies in levels the title does not hold. Expected: less card memory, fewer textures waiting |
| `evictoff` | `VICTORY_SLOT_EVICT=0` | **the spec's variant `evict` (`=1`) is the baseline**: `victory play` already sets it to 1 (start above 85 % of the budget, stop under 75 %, at most 256 MB per sweep). The informative run is with it off. Expected: card memory higher |
| `room` | `VICTORY_TEXTURE_ROOM_PERCENT=80` | the texture queue's line at 80 % of the budget instead of the built-in 90 % for this budget. Expected: less card memory, more textures waiting |

All values go to `victory play` with `--set`, which overrides the layer's own table of defaults.

## Command

`<bench>` is the session folder, `<game exe>` the title's executable. Windows PowerShell 5.1 drove it.

```
scarturtlett bench --label E1-<variant>-<n> --layer nvidia --process victory.exe
    --log-dir <bench>\home-nvidia\logs --out <bench>\experiments\E1\runs\<variant>\<n>.jsonl --seconds 200
    --route cell --scene-timeout 420 --keys-file <keys> --steps-file <the recorded walk>
    -- powershell -NoProfile -ExecutionPolicy Bypass -Command "$env:VICTORY_HOME='<bench>\home-nvidia';
       $env:VICTORY_CACHE_DIR='<bench>\cache-nvidia'; $env:VICTORY_DATA_DIR='<fresh copy of the template>';
       $env:VICTORY_STREAMLINE_DIR='<Streamline folder beside the Slim_Shady build>';
       $null | & '<bench>\build-nvidia\release\victory.exe' play '<game exe>' --series-s --dlss performance
       --no-framegen-ready --fps 30 --set 'VICTORY_KEYS_FILE=<keys>' [--set '<NAME=VALUE>'] *> '<console>'"
```

Order, 30 s apart, one game process at a time: `base`, `bar`, `levels`, `evictoff`, `room`, then the same again (`levels-2`
was repeated once, see below). Warmed cache `cache-nvidia` reused, a fresh data folder per run. Two helpers ran beside each run:
a screenshot of the game window every 10 s from the scene start (PrintWindow, 960 px wide), and a watch on system commit
that would stop the game if available commit fell under 2800 MB twice in a row or `C:` under 15 GB (it never fired; the commit
limit was 57 029 MB after the pagefile was enlarged to 24 GiB, and it never grew). Comparison is `scarturtlett report --a
runs\base --b runs\<variant>`. A first attempt of this experiment, at the limit of 39.4 GiB, was stopped by the 95 % commit rule
before the scene and is not part of these numbers.

## Result

Complete: 10 runs, all with `being_made` median 0 (cache warm; maximum 0 to 3). Device-removed, out-of-memory and allocation-failure
lines in the layer's logs: 0 in every run. Frame times below are medians over the frame lines after the scene start (each line is
a five-second mean). First figure is run 1, second is run 2.

| Metric | base | bar | levels | evictoff | room |
|---|---|---|---|---|---|
| process dedicated VRAM, median (MB) | 5585 / 5691 | 5612 / 5634 | 5700 / 5716 | 5678 / 5712 | 5397 / 5606 |
| process dedicated VRAM, max (MB) | 5648 / 5736 | 5701 / 5728 | 5731 / 5750 | 5717 / 5741 | 5508 / 5656 |
| samples above the DXGI local budget (5085 to 5233 MB) | 100 / 100 % | 100 / 100 % | 100 / 100 % | 100 / 100 % | 86 / 100 % |
| DXGI local in use, median of the layer's room lines (MB) | 5900 / 5878 | 5887 / 5810 | 6602 / 6961 | 5796 / 5816 | 5386 / 5625 |
| adapter-wide VRAM, median, `nvidia-smi` (MB) | 5907 / 5935 | 5895 / 5882 | 5943 / 5942 | 5909 / 5941 | 5629 / 5838 |
| process shared GPU memory, median (MB) | 8074 / 7822 | 7865 / 7902 | 8419 / 9440 | 8254 / 7878 | 7842 / 7884 |
| private bytes, peak (MB) | 21840 / 21824 | 21618 / 21982 | 22960 / 23821 | 22175 / 21946 | 21651 / 21562 |
| working set, peak (MB) | 22134 / 24320 | 23194 / 24515 | 24110 / 24242 | 24235 / 24230 | 24437 / 23977 |
| system commit, peak (MB, limit 57 029) | 40072 / 39662 | 39859 / 39879 | 40871 / 41663 | 40030 / 39735 | 39528 / 39362 |
| available commit, minimum (MB) | 16979 / 17367 | 17168 / 17156 | 16141 / 15374 | 16999 / 17288 | 17512 / 17668 |
| textures waiting, median | 17191 / 16030 | 15966 / 15951 | 21304 / 21721 | 16284 / 15408 | 17218 / 16703 |
| texture copies in the layer's accounting (MB) | 3110 / 3071 | 3096 / 2956 | 4156 / 4153 | 2964 / 3003 | 2573 / 2792 |
| frame ms, median of all lines | 88.2 / 103.4 | 96.0 / 82.2 | 266.2 / 222.8 | 80.0 / 80.1 | 70.2 / 78.4 |

Frame ms by draws per frame (median; frame lines behind it in brackets):

| Band | base | bar | levels | evictoff | room |
|---|---|---|---|---|---|
| 1 to 3k | 60.2 (10) / 57.0 (8) | 84.1 (7) / 50.6 (7) | 277.0 (6) / 213.2 (6) | 57.8 (10) / 58.0 (8) | 55.2 (8) / 52.6 (7) |
| 3 to 4.5k | 72.3 (3) / 103.5 (13) | 86.0 (8) / 67.5 (7) | 248.4 (10) / 188.8 (7) | 76.6 (2) / 79.6 (5) | 68.8 (13) / 63.6 (6) |
| 4.5 to 6.5k (busiest) | 92.8 (24) / 111.4 (16) | 104.0 (21) / 87.3 (23) | 264.7 (18) / 222.6 (17) | 83.5 (23) / 90.0 (26) | 76.1 (17) / 80.0 (24) |
| 6.5 to 9k | 102.0 (2) / 145.5 (1) | 113.8 (2) / 96.1 (2) | 335.3 (1) / 261.3 (6) | 89.2 (4) / none | 81.2 (1) / 85.8 (2) |

Busiest band, median of the two runs (min to max): base 102.1 (92.8 to 111.4); bar 95.7 (87.3 to 104.0); levels 243.7 (222.6 to
264.7); evictoff 86.8 (83.5 to 90.0); room 78.1 (76.1 to 80.0). The two base runs differ by 19 ms in that band, which is the size
of the noise.

Counters read from the layer's logs, run 1 / run 2:

| Counter | base | bar | levels | evictoff | room |
|---|---|---|---|---|---|
| texture bytes uploaded over the run (MB) | 2175 / 2587 | 2922 / 2915 | 7148 / 7023 | 2698 / 2760 | 2380 / 2270 |
| textures uploaded over the run (thousands) | 66.5 / 73.2 | 79.5 / 70.9 | 41.1 / 38.9 | 72.2 / 75.9 | 64.4 / 69.7 |
| host copies of levels viewed alone, MB on the card (title memory whole, MB) | 1575 (11700) / 1792 (13235) | 2265 (15972) / 1661 (12560) | line absent | 1750 (12489) / 1911 (13417) | 1506 (11260) / 1629 (12025) |
| title buffers refused a card copy, over the run | 1024 / 864 | 864 / 704 | 4096 / 3072 (761 / 509 MB) | 896 / 640 | 384 / 704 |
| card-memory host copies in the layer's accounting, median (MB) | 873 / 875 | 891 / 935 | 175 / 444 | 878 / 881 | 893 / 885 |
| texture queue "no room" share of the room lines | 100 % | 100 % | 100 % | 100 % | 100 % |

### The incomplete first attempt of `levels-2`

The process left about 80 s after it started, before the scene (bench record `process exited early`, kept in
`runs-failed/levels-2-attempt1.jsonl`). The layer's log shows about 32 s with no frame and then the title's own crash reporter
(its upload is blocked by the layer); the layer wrote no error. One of three `levels` attempts; the eight first attempts of the
other variants all completed. A single event, not attributable to the switch. The repeat completed and is the run in the tables.

### Screenshots (every 10 s, 20 per run; 56 viewed)

The file name counts seconds from when the helper first saw a frame line of 1000 or more draws, 5 to 10 s before the bench's
scene start, so `060.png` is about 50 s after the scene start (standing still) and `120.png` and `180.png` fall in the walk.
Framing differs between runs (key replay drifts, and the game covers different ground at 3 and at 15 frames a second), so only
things visible in both are compared.

- The frame counter drawn on the screenshots reads 2.9 to 4.9 in `levels` and 7.7 to 20.9 elsewhere (one isolated 2.7 in
  `evictoff-1` at 120 s).
- Black or untextured items are present in the baseline too: in `base-1` a character's face is a black mask at 160 and 180 s.
  They appear in other variants in different runs: black faces (`bar-1` 060 and 180, `bar-2` 160, `evictoff-2` 120 and 160,
  `room-1` 180), a black marbled table top in place of a light blue one (`bar-2` 140 and 200, `evictoff-1` 140, 180, 200,
  `room-1` 180 with white and black blotches), black squares in place of the labels on hanging net bags (`bar-2` 120 and 140,
  `room-1` 120 and 140, `room-2` 120, 140, 180). None of those squares is visible in the base or `evictoff` shots where the bags
  are in view, and the black table top is not in any base shot that shows the table. Two runs per side and different moments and
  angles do not allow assigning either pattern to a switch; the queue is saturated in every variant, which would leave
  different textures unloaded in different runs.
- No wrong colours, no visibly low-resolution textures and no flicker were visible in still images in any variant (the images are
  960 px wide, which hides fine detail). A grainy skin pattern in close-ups at 060 is in the base as well.
- `levels` shows no black faces or table top in its ten images, and several of its images are darker than the base ones; the
  framing differs, so the screenshots cannot say whether that is the variant.

## Verdicts

| Variant | Verdict |
|---|---|
| `bar` | **No measurable effect.** VRAM, shared memory, private bytes and frame time within the base spread. The tool's two "better" marks (whole-adapter VRAM 32 MB lower, 650 fewer textures waiting) are small |
| `levels` | **Hurts.** Frame time 2.4 times (busiest band 222.6 to 264.7 ms against 92.8 to 111.4), DXGI in use 0.7 to 1.1 GB higher, private bytes +1.6 GB, commit peak +1.4 GB, textures waiting +30 %. No picture damage that could be told from the baseline's |
| `evictoff` | **No measurable effect on memory.** Frame time lower in the busiest band (ranges do not overlap) and private peak 230 MB higher; not attributable |
| `room` | **Helps, moderately.** DXGI in use 250 to 510 MB lower, adapter-wide 100 to 300 MB lower, frame time about 20 % lower in the busiest band and lower in two more bands (ranges do not overlap), peak private and commit slightly lower. Textures waiting unchanged. Possible small visual cost not shown (black bag labels in both runs) |

## Why, from the source

**`levels`.** The switch is meant to make title textures reserved resources that hold tiles only for the levels the title holds
(`tiles.rs`). In these runs it never did: the layer enables it (`tier=4 on=true`), but the line `textures with levels on
demand`, printed every five seconds once such a texture exists (`tiles::status`, silent while the count of textures made is 0),
is absent from all three logs, and the layer does not say why a texture was refused the tiled form. Worse, `held_only()` in
`resource.rs` is `VICTORY_HELD_LEVELS != 0 && !tiles::wanted()`: turning the switch on **turns the default "from the first
level a view shows" handling off**. That default keeps 23 to 26 thousand host copies in the base as levels viewed alone (1.6 to
1.8 GB on the card for 11.7 to 13.2 GB whole). Without it the copies are whole again: 7.0 to 7.1 GB of texture bytes uploaded
against 2.2 to 2.6 GB (three times; fewer but larger textures), texture copies on the card 3.1 to 4.15 GB, DXGI in use 1.4 to
1.7 GB over the budget, and the layer refused card copies to 3072 to 4096 title buffers (509 to 761 MB) against 864 to 1024
(71 to 81 MB); those buffers are then read across the bus. The frame times follow the upload and bus counts; I did not separate
the share of each. The experiment measured the cost of losing the held-levels handling, not of reserved resources.

**`bar`.** The path ran: the line `card memory the CPU maps supported=true`, written when the first such buffer is made, is in
both `bar` logs and in no base log, and no failure was logged. But the layer's own total for card-memory copies (it includes the
mapped windows) was 891 and 935 MB against 873 and 875 in the base: at most 18 to 60 MB, not 512. The code puts a window there
only while the card is under 80 % of its budget (the load phase, before the textures fill it) and first tries to place the window
in the title's own memory. The source comment's benefit is GPU time, not memory.

**`room`.** The line falls from 4.7 GB (90 %, the built-in rule) to 4.17 GB. The queue still says "no room" at every report
and still admits some first uploads above the line on purpose, yet texture copies fell 280 to 540 MB, DXGI in use 250 to 510 MB,
and fewer title buffers were refused a card copy (384 and 704 against 1024 and 864). Consistent with the numbers, not proven by
the logs: with the card less over its budget (5.4 to 5.6 GB in use against 5.9 GB; budget 5.2 GB) the video memory manager
moves less to system memory and more title buffers keep a card copy.

**`evictoff`.** Switching eviction off changed neither process VRAM (ranges overlap) nor textures waiting; DXGI in use was 60 to
100 MB lower. With the card at 110 to 113 % of its budget the eviction (on from 85 %) should be active all the time and
did not keep VRAM under the budget; the queue refills what it frees. The counters of eviction are not in the log, so how much it
released is not visible.

## What it implies for section 5.6 of the spec

1. **GPU upload placement.** In the reference layer it moved tens of MB of a 512 MB allowance and only works while the card has
   a fifth of its budget free, which it does not after the load. The per-frame stream ring in a GPU upload heap must be reserved
   first under the one budget authority, with the textures taking what is left; "while there is room" is not a design.
2. **Mip levels on demand through reserved resources.** The benefit the layer's notes expect already exists in the baseline as
   "start at the first level a view shows" (1.6 to 1.8 GB on the card for 11.7 to 13.2 GB whole), and losing it cost three times
   the upload bytes and 2.4 times the frame time. What this experiment leaves open is whether reserved resources add anything
   over that, since none was created. For us: keep the cheap first-level rule as the base, and measure reserved resources as an
   addition that never turns the base off.
3. **Eviction.** A high/low water eviction (85 % / 75 %) did not keep the card under its budget and its removal changed nothing
   measurable. The budget has to be kept by **admission**: refuse new texture uploads once use passes the ceiling, instead of
   evicting and refilling.
4. **How much texture budget to leave free.** In all runs DXGI in use minus the layer's texture copies is about 2.8 GB of
   residents that are not textures (render targets, buffer copies, DLSS), and the base ran at 113 % of the budget with the line
   at 90 %, 103 to 108 % with it at 80 %, with faster frames. Under a 5.2 GB budget the texture ceiling that keeps the card
   inside it is about 2.4 GB (46 %), not 90 %. Each megabyte taken off the line took about 0.7 MB off the use (two points,
   range 0.5 to 1.0), so a line near 70 % would have been needed. The rule for our budget authority should be budget minus the
   measured non-texture residents minus a margin, not a fixed percentage.
5. **Host commit counts too.** The layer holds 21.3 GiB of private bytes and 8 to 9 GB of shared GPU memory per process; in the
   first attempt, at the old 39.4 GiB commit limit, system commit reached 99.5 % before the scene. The budget authority should
   count host commit as well as VRAM.

## Limits

Two runs per side: "better" or "no difference" in the tool's reports only says that the min-max ranges did or did not overlap;
it is not a significance test. One title, one scene, one route, one PC and card. The base itself varies by 19 ms in the busiest
band between its two runs, and bands with fewer than three frame lines do not count. The five-second frame lines mix the
initial cutscene with the walk. The screenshots are 960 px wide and taken at different moments and angles, so visual differences
are reported literally and not attributed. The layer prints no counters for slot eviction or for the number of windows in the
upload heap, so those two switches are judged from their effects on the totals only.

## Second screening (E2), 2026-11-30: one short run per variant

Hypothesis: one of the reference layer's remaining memory switches, or a smaller
memory limit told to the title, lowers the process's private memory or its video
memory in the `cell` scene.

Method: `scarturtlett bench`, route `cell`, 100 s measured, one run per variant
(a screening: a variant that moved memory would have been repeated; none was).
Builds of other work ran on the machine at the same time, so frame times are
not valid and are not quoted. The limit variants use a local copy of the
reference layer, outside this repository, patched to tell the title another
limit in its memory-statistics answer and to log each question.

| Variant | Private MB, peak | Process video memory MB, median / peak | Adapter samples above budget |
|---|---|---|---|
| base | 21607 | 5479 / 5534 | 100% |
| limit told to the title 6800 MB | 21759 | 5579 / 5644 | 100% |
| limit told to the title 6200 MB | 21673 | 5544 / 5604 | 100% |
| video memory budget capped at 4800 MB | run incomplete: the title crashed about 35 s after the scene started | – | – |
| allocator trim on | 21896 | 5559 / 5646 | 100% |
| storage staging 32 MiB | 21875 | 5630 / 5722 | 100% |
| texture room 70% | 21254 | 5284 / 5377 | 96% |

Other observations: the title asked for its memory statistics 24 times in each
of the three runs that logged it, all while the process had committed about
6.0 to 6.1 GB (the layer answers with the process's commit as "used"), that is,
during start-up only.

Verdict: refuted for every variant that completed. Private memory stayed within
21.3 to 21.9 GB (a spread of 3%, with one run each), and only the texture room
moved video memory, by about 0.2 GB. The limit told to the title, between 6200
and 7776 MB, changed nothing measurable. The capped-budget crash is one run and
was not investigated. The memory cost of the reference layer in this scene is
not a matter of its switches.
