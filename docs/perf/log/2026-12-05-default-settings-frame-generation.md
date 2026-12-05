# The default settings with and without frame generation

Date: 5 December 2026. Reference PC of `docs/perf/baseline.md` (i5-13450HX, RTX 3050 6 GB laptop,
driver 610.88, 32 GB RAM, Windows 11 build 26200). Release build of the runtime code of the first
public commit. Route `cell`, 100 s measured after the scene starts, warm caches (`shaders`,
`warm --used`, one warm-up run not counted), the menu's settings file of `docs/perf/method.md`.

**Question.** What do the settings `play` starts with give on this card, with frame generation
and without it, and is the frame rate steady?

**Commands.** Three runs a side, alternated (on, off, on, off, on, off), each under
`scarturtlett-bench bench --route cell --seconds 100`:

    A  scarturtlett play <game exe> --series-s --dlss performance --framegen 2 --fg-type fsr --fps 30
    B  scarturtlett play <game exe> --series-s --dlss performance --no-framegen-ready --fps 30 --set VICTORY_FRAMEGEN=0 --set VICTORY_FSR_FRAMEGEN=0

(The two `--set` are needed here because the menu's settings file of the measured set-up asks for
frame generation, and the menu's file wins over the options. Without such a file
`--no-framegen-ready` is enough.)

The log's first line confirms the switches: `VICTORY_FRAMEGEN=1 VICTORY_FSR_FRAMEGEN=1` in A, both
`0` in B; `VICTORY_DLSS_MODE=performance`, `VICTORY_DLSS_PRESET=e`, `VICTORY_FRAME_INTERVAL_US=33333`
in both.

**Result, per run.** Frame figures are the log's frame lines after the scene start (20 a run, each
the mean of about five seconds). They count frames the title rendered, not frames shown.

| Run | Rendered fps, median (min-max of the lines) | Frame ms, median (max) | Private MB, peak | Adapter VRAM MB, median | Adapter samples above 5233 MB | Free RAM MB, minimum |
|---|---|---|---|---|---|---|
| A1, FG on | 13.6 (10.6-18.5) | 73.6 (94.1) | 19890 | 5161 | 22% | 34 |
| A2, FG on | 14.5 (9.8-19.4) | 69.0 (102.3) | 20169 | 5186 | 17% | 454 |
| A3, FG on | 13.4 (9.1-17.8) | 74.7 (110.2) | 19911 | 5323 | 88% | 453 |
| B1, FG off | 14.2 (8.4-20.0) | 70.5 (118.9) | 19772 | 5229 | 49% | 154 |
| B2, FG off | 14.3 (9.8-21.7) | 70.8 (102.2) | 19910 | 5000 | 0% | 664 |
| B3, FG off | 14.6 (10.7-19.5) | 68.7 (93.6) | 19665 | 5074 | 0% | 356 |

The adapter figure is of every process on the card (a browser and other programs were open), from
`nvidia-smi`; 5233 MB is the budget `probe` printed for the card. The runtime's own budget lines
(what it has in use against the budget Windows gives it at that moment) were never over.

**Result, compared** (`scarturtlett-bench report --a <A> --b <B>`, median and min-max of the three runs):

| Metric | FG on | FG off | Verdict |
|---|---|---|---|
| frame ms, 1-3k draws | 59.5 (58.6-64.0) | 57.2 (55.6-64.8) | no difference |
| frame ms, 3-4.5k draws | 84.6 (81.8-86.2) | 78.2 (73.7-85.7) | no difference |
| frame ms, 4.5-6.5k draws | 74.8 (69.0-78.7) | 67.5 (64.8-70.9) | no difference |
| private MB, peak | 19911 (19890-20169) | 19772 (19665-19910) | no difference |
| system commit above pre-launch MB, peak | 25431 (24557-25745) | 24762 (24540-24895) | no difference |
| adapter-wide dedicated VRAM MB, median | 5186 (5161-5323) | 5074 (5000-5229) | no difference |
| process dedicated VRAM MB, median | 4789 (4670-4806) | 4598 (4575-4617) | FG off lower |
| room lines over the budget | 0.0% | 0.0% | no difference |
| dropped draws per frame, median | 637 (592-683) | 766 (394-844) | no difference |

With frame generation on, the runtime's log says FSR 3 holds 144 MB of the card's own memory and
29 MB of the PC's shared, and counts 1242, 1345 and 1274 presents with it on in the three runs,
none with it off and no failed dispatch.

**Without the 30 fps cap** (`--fps 1000`; two runs with frame generation, one without, so an
observation and not a comparison): rendered fps median 13.0 and 13.2 with, 14.4 without; one run
had a five-second line at 2.9 fps (342 ms a frame).

**Verdict.**

- The title renders about 13 to 15 frames a second on this card in this scene, with or without
  frame generation: frame generation does not change the rendered frame time beyond the spread of
  the runs.
- The frame rate is **not steady**: five-second means range from about 8 to 22 fps inside one run.
- Frame generation costs about 190 MB of the process's video memory (median 4789 against 4598 MB)
  and nothing measurable in RAM.
- The runtime stays inside the budget it is given in every run (no room line over it), but the
  card as a whole, with the other programs open, was above 5233 MB in part of four of the six
  runs, and the PC was nearly out of free RAM in all of them (34 to 664 MB at the lowest).
- Not measured: how many frames reach the screen with frame generation on. The tool counts
  rendered frames; "2x" is what is asked for, and no figure here shows it was delivered.
- Removing the cap gave nothing in three runs.