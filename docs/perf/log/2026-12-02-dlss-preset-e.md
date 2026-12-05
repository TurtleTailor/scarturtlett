# 2026-12-02: DLSS preset E (the CNN model) in place of NGX's default (`VICTORY_DLSS_PRESET=e`)

**Hypothesis.** In the measured scene the card is 95 to 98% busy and the title's frames take about
69 ms on it (about 14 a second, shown as 27.5 with frame generation); 30 shown a second needs
66.7. DLSS super resolution runs once per title frame (960x540 to 1920x1080). With preset 0,
Streamline 2.14.16 / NGX 310.9.16 picks its default model for the performance mode, a
transformer; preset E is the convolutional model, which costs the card less per upscaling.

**Command.** The measured `cell` route (`run-variant-fg.ps1`, unchanged: Series S, DLSS
performance, FSR 3 frame generation x2, 30 fps), main's release build (fe9b428 / db951c3),
interleaved, three runs each: `pbase` (default) and `prese` (`--set VICTORY_DLSS_PRESET=e`).
PresentMon 2.6 from the moment the scene is seen, 100 s. Three runs of the default (`hbase`)
were made earlier the same morning, and nine more with preset E later, as the base of other
tests: six with `--set` (`ebase`, `ebase2`) and three with the branch's build and no `--set`
(`g5`, see `2026-12-02-alias-targets-off.md` on main). Twelve runs of E and six of the default in
all. Only this mode was measured (Series S, DLSS performance, 960x540 to 1920x1080); quality,
balanced and DLAA have no number here.

**Result.**

| | mean fps | p90 ms | p99 ms | >= 100 ms | >= 250 ms | card busy ms / present |
|---|---|---|---|---|---|---|
| default (`pbase`) | 27.7, 27.3, 26.6 | 71.0, 74.2, 75.4 | 133, 133, 128 | 72, 90, 79 | 4, 3, 3 | 32.3, 32.6, 33.3 |
| default (`hbase`, earlier) | 27.5, 27.5, 27.5 | 68.1, 68.0, 71.8 | 140, 127, 125 | 80, 72, 82 | 1, 1, 3 | 32.4, 32.6, 32.6 |
| preset E (`prese`) | 28.7, 28.7, 28.7 | 68.2, 71.1, 68.5 | 120, 123, 119 | 64, 77, 60 | 2, 4, 5 | 30.7, 30.4, 30.5 |
| preset E (`ebase`, `ebase2`) | 29.0, 28.6, 27.7, 29.0, 28.9, 28.5 | 64.9 to 68.6 | 115 to 131 | 51 to 69 | 1 to 4 | 30.4 to 31.6 |
| preset E (`g5`, the branch's build) | 28.9, 27.8, 28.1 | 66.1 to 72.0 | 124 | 64 to 79 | 2 to 5 | 30.2 to 31.0 |

Means: preset E 28.6 fps (27.7 to 29.0 over twelve runs), the default 27.3 (26.6 to 27.7 over six).

Pictures at the route's fixed points (captures every 10 s) show no artefact either way; the
cut-scene frames do not fall on the same instant in two runs, so they are compared by eye only.

**Verdict.** Kept as `play`'s default (branch `g5-dlss-preset-e`, for the maintainer to merge): about
+4.6% frames a second (28.6 against 27.3 on average), about 6% less of the card's time per present,
fewer frames of 100 ms and more. The transformer model stays one menu step away (F1, DLSS MODEL,
DEFAULT); it is sharper in motion, and costs the card about 2 ms more per present here (two presents per title frame).
