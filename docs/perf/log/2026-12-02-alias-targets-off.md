# 2026-12-02: targets on the title's physical pages turned off (`VICTORY_ALIAS_TARGETS=0`)

**Hypothesis.** A timing run of the diagnostics build (`VICTORY_GPU_TIMING=1`,
`VICTORY_D3D12_DRED=1`) put the layer's alias copies at 2.1 ms of the card a title frame in
about 73 commands. `play` sets `VICTORY_ALIAS_TARGETS=1` (targets made on the title's physical
pages; its log line says it saves about 228 MB of the card's memory). With the card 95 to 98% busy
and, with DLSS preset E, about 500 MB under its budget, giving the memory back for the copies'
time might pay.

**Command.** The measured `cell` route (`run-variant-fg.ps1`, unchanged), the build of branch
`g5-dlss-preset-e` (5f2eda3, preset E by default; the log says `preset=5`), interleaved, three
runs each: `g5` (default) and `g5noalias` (`--set VICTORY_ALIAS_TARGETS=0`). PresentMon 2.6 from
the moment the scene is seen, 100 s.

**Result.**

| | mean fps | p90 ms | p99 ms | >= 100 ms | card busy ms / present | process VRAM MB, median / peak | samples over budget |
|---|---|---|---|---|---|---|---|
| default | 28.9, 27.8, 28.1 | 66.1, 71.6, 72.0 | 124, 124, 124 | 64, 79, 70 | 30.2, 31.0, 30.9 | 4,610 / 4,685; 4,654 / 4,743; 4,804 / 4,895 | 0%, 0%, 0% |
| `ALIAS_TARGETS=0` | 28.2, 28.3, 28.1 | 69.2, 69.5, 67.2 | 130, 131, 132 | 73, 79, 80 | 30.9, 30.9, 31.2 | 4,806 / 4,950; 4,734 / 4,935; 4,866 / 5,011 | 11%, 3%, 47% |

**Verdict.** Refuted: no gain in frames, a little worse at p99, and 100 to 200 MB more of the
card's memory, over the system's budget in up to half of the samples. The switch stays on.
The `g5` runs also confirm the branch's default in the title: 27.8 to 28.9 fps against 26.6 to
27.7 for NGX's default model on main earlier the same morning.
