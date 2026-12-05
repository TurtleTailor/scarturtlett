# 2026-12-02: runs after the rename to scarturtlett

**Hypothesis.** The move of the Slim tree to the root and the rename
(victory -> scarturtlett) change no behaviour; the measured `cell` run matches
the eighth round (`fgdef`).

**Command.** `bench\experiments\SLIM\scripts\run-variant-fg.ps1 -Variant migr -N <n>`
(100 s on the `cell` route, FSR 3 frame generation, DLSS performance, Series S,
30 fps cap), with `scarturtlett.exe` and `scarturtlett-bench.exe`; report:
`scarturtlett-bench report --runs bench\experiments\SLIM\runs\migr --vram-budget-mb 5233`.
RTX 3050 6 GB laptop, Windows 11.

**Result.**

| Run | being made (median / max) | Frame ms, median | Private MB, peak | Process VRAM MB (median / peak) | GPU % | Dropped draws |
|---|---|---|---|---|---|---|
| fgdef-1 (before) | 0 / 0 | 74.8 | 18835 | 5008 / 5117 | 94 | 376 |
| fgdef-2 (before) | 0 / 0 | 82.3 | 18645 | 4843 / 4927 | 93 | 562 |
| migr-1 | 490 / 750 | 291.9 | 17957 | 5348 / 5479 | 7 | 650 |
| migr-2 | 178 / 394 | 85.8 | 19213 | 4894 / 5027 | 77 | 881 |
| migr-3 | 448 / 601 | 83.3 | 18955 | 4797 / 4897 | 77 | 609 |
| migr-4 | 10 / 288 | 93.3 | 19608 | 4754 / 4943 | 74 | 708 |

What each run had:

- migr-1: the F1 menu's settings file was missing (renamed to
  `scarturtlett-settings.txt`, and the old one was gone), so the run started
  with the defaults: no `VICTORY_F16_NEAREST`, so no warmed translation matched.
  Black screen.
- migr-2 and migr-3: settings restored, identical to fgdef-2 except paths.
  Pipelines kept being made during play: the rename changed the DXIL
  (`llvm.ident` in `scarturtlett-shader/src/emit/shader.rs`), so every library
  and driver-cache entry was new, and `warm --used` with ten processes left the
  driver's cache only partly filled.
- migr-4: after `warm --used --again --jobs 1` until a pass took 54 s (p90 12 ms),
  "host pipelines all made" is logged again, ~40 s after the start.

**Verdict.** The rename itself did not break the runtime: same scene, same
memory. Pipelines are ready on time again after the single-process warm. Frame
time over migr-2..4 (83-93 ms) is within or just above the spread of the
earlier runs (75-82 ms), and GPU use is lower (74-77% against 93-94%). One run
each is not enough to call this a regression or not; a series is needed
before the next change is compared against it.

## Series after the warm (post-1..3)

Same command, `-Variant post -N 1..3`, run back to back after
`warm --used --again --jobs 1`.

| Run | being made | Frame ms, median | Private MB, peak | Process VRAM MB (median / peak) | Adapter samples above budget | GPU % | Dropped draws |
|---|---|---|---|---|---|---|---|
| fsrgate-1 (before) | 0 / 0 | 83.7 | 18718 | 4860 / 4963 | 86% | 93 | 866 |
| fsrgate-2 (before) | 0 / 0 | 74.9 | 18841 | 4923 / 5009 | 87% | 96 | 866 |
| post-1 | 0 / 0 | 89.1 | 19964 | 5038 / 5165 | 91% | 82 | 625 |
| post-2 | 0 / 0 | 96.3 | 19557 | 4759 / 4881 | 21% | 85 | 416 |
| post-3 | 0 / 0 | 89.4 | 19776 | 4933 / 5059 | 70% | 86 | 430 |

**Verdict.** A regression: every run after the rename (mean 91.6 ms) is slower
than every run before it (fgdef-1/2, fsrgate-1/2; mean 78.9 ms), about +13 ms
(+16%), with the GPU less busy (82-86% against 93-96%) and no pipelines made
during play. The rename changed no logic; what else changed with it is the
compiler (the merged workspace pins 1.100.1, the Slim tree was built with
1.98.1) and about 1 GB more private memory at peak. Not yet attributed.
