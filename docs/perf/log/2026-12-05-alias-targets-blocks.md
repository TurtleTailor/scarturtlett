# 2026-12-05: black blocks in the open world and `VICTORY_ALIAS_TARGETS`

**Hypothesis.** The black rectangular blocks seen in the open world on an RTX 3050 6 GB come
from render targets made on the title's physical pages (`VICTORY_ALIAS_TARGETS=1`, what `play`
set): with every such texture given memory of its own (`0`) they do not appear.

**Command.** `play <game exe> --series-s --dlss performance --framegen 2 --fg-type fsr --fps 30`
from one save in the open world, the camera left where the save puts it, three captures of the
window at 20, 30 and 40 s after the scene is seen. Two variants interleaved, five runs each:
`off` (`--set VICTORY_ALIAS_TARGETS=0`) and `base` (the default, `1`). A capture counts as "with
blocks" by the share of near-black pixels in a fixed region of it. The card's memory is the
process's own, from the log's memory line at the end of the run. Shader caches warm.

**Result.**

| run | `off`: captures with blocks | `off`: card MB | `base`: captures with blocks | `base`: card MB |
|---|---|---|---|---|
| A | 0 of 3 | 4,436 | 3 of 3 | 4,325 |
| B | 0 of 3 | 4,447 | 3 of 3 | 4,360 |
| C | 0 of 3 | 4,496 | 3 of 3 | 4,302 |
| D | 0 of 3 | 4,427 | 0 of 3 | 4,315 |
| E | 0 of 3 | 4,478 | 2 of 3 | 4,313 |

`off`: no run with blocks in five, 4,457 MB on average. `base`: four runs with blocks in five,
4,323 MB on average. Four more `off` runs at other times of the day had none either, and a run
that walks for about 20 s was clean by eye. A run is with or without blocks from its start; runs
with blocks come in streaks over the day (three `base` runs in a row earlier had none), so only
the interleaved runs count.

What did not remove them, each tried in runs of its own: mode `2` (no discard); leaving
depth-only targets out; clearing a target after its discard (the title ends at the start). The
set of shared targets and their layout are the same in runs with and without blocks.

**Verdict.** Confirmed: the blocks come from the shared targets. `play` now sets
`VICTORY_ALIAS_TARGETS=0`, at a cost of about 135 MB of the card's memory on this route (100 to
200 MB and samples over the system's budget in `2026-12-02-alias-targets-off.md`, whose verdict
this replaces). The cause inside the mechanism is not found; `--set VICTORY_ALIAS_TARGETS=1`
turns it back on for whoever looks for it. Not measured with DLSS Frame Generation: the card
does not have it.
