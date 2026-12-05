# 2026-12-02: textures in the PC's memory cut from blocks (`VICTORY_PC_TEXTURE_BLOCKS`)

**Hypothesis.** While the card has no room and `VICTORY_TEXTURES_IN_PC=1`, each new texture
was a committed resource of its own in the PC's memory, and its creation, a synchronous
`MakeResident` and `host::mapped` (a copy on a queue of its own, waited for) ran on the
thread that made it. In one scene of 90 seconds that was 43,428 textures (4.6 GB), about
35,000 creations and releases, 23 seconds of creation and sixteen frames of a quarter of a
second or more (the longest 1.1 s). Cutting those textures from blocks of 64 MiB of the same
memory (made resident and mapped once per block, pieces used again) takes the creation off
the frame: fewer and shorter long frames, the same pictures. The change is behind
`VICTORY_PC_TEXTURE_BLOCKS` (on unless `0`) so that the same scene can be run both ways.

**Command (the part measured here: the cost of creating textures, on the adapter).**

```powershell
$env:CARGO_TARGET_DIR = "<a target folder of its own>"
cargo test -p scarturtlett-gpu --lib -- --ignored --nocapture --test-threads=1 pool::pc
```

The second test makes 600 BC7 textures of 256 x 256 with 9 levels (a piece of 128 KiB each;
the scene's mean was about 106 KB) first one by one as `host_texture_made` made them
(`CreateCommittedResource` in a custom heap of the PC's pool with `CREATE_NOT_RESIDENT`,
then `host::resident` and `host::mapped`), then cut from blocks (`pool::pc`), timing each.
RTX 3050 6 GB laptop, Windows 11, the unoptimised `test` profile (the time is the driver's),
the card possibly shared with a measurement run of the title in another process.

**Result.**

| | 600 textures in all | each | the longest one |
|---|---|---|---|
| committed one by one, resident and mapped each | 138.2 ms | 230.3 us | 789 us |
| cut from blocks (3 blocks, 1 made ahead of need) | 8.6 ms | 14.3 us | 2.9 ms (a block made inline) |

(One run of five; the others, all with the same shape: committed 127 to 142 ms in all, 0.8 to 2.1 ms
for the longest; cut from blocks 6.3 to 9.2 ms in all, 0.09 to 3.0 ms for the longest, which is the
block when one was made inline.)

On the card, the other test checks that textures cut from blocks lie in the PC's memory, take
no aliasing barrier, that a block is made resident and mapped once however many textures it
holds (`host::resident` and `host::mapped` counted: two blocks, two of each, for twelve
textures of 5 MB), that the card writes and reads back what it is given in such a texture, and that
the places of textures that were let go are used again in their block after the rest, with no block
made for them.

**Verdict.** A micro-measurement of the creation only, not a claim about frames. On this card,
creation is some sixteen times cheaper per texture when cut from blocks, and the one
long call is the block (a few milliseconds, made ahead of need when it can be). Whether the
frames of the scene improve is **not measured**: no run of the title was made for this
change. What to run: the same route and settings twice, `--set VICTORY_PC_TEXTURE_BLOCKS=0`
and the default, and compare the frames of 250 ms and more, the log's `new memory waited
for` and `new card memory waited for until it is mapped` lines (times and totals), the
`the pass over textures picked by index` line's ms making host copies, and the new
`textures in the PC's memory cut from blocks` line (blocks made and given back, textures
made one by one instead).

**Risks to look at in that run.** A block is one allocation of 64 MiB: if the system pages
PC memory out under pressure it pages a whole block, and a block with one live texture in it
holds 64 MiB (up to two empty blocks more are kept). A texture too large for half a block
(32 MiB) is still made on its own.

## Measured in the title (added after the micro-measurement)

**Command.** The measured `cell` route of `bench/experiments/SLIM/scripts/run-variant-fg.ps1`
(`play --series-s --dlss performance --framegen 2 --fg-type fsr --fps 30`, the menu's settings),
100 s of scene, three runs each way, pipelines warmed first with `warm --used --again --jobs 1`
until a pass took under a minute (no pipeline was being made in any run). Before: the release
build of main 5bba140. After: this branch with the fix that keeps textures not uploaded whole
out of blocks (a00dcfc); `VICTORY_PC_TEXTURE_BLOCKS=0` takes the same path as before, so the
A/B is by build. Frames from PresentMon 2.6 (`FrameTime` of every present, frame generation
on, so two presents per rendered frame), the scene window aligned by QPC. RTX 3050 6 GB laptop.

**Result.**

| run | frames >= 250 ms | >= 500 ms | time in frames >= 250 ms | >= 100 ms | p99 ms | p99.9 ms | longest ms | 0.1% low fps | mean fps |
|---|---|---|---|---|---|---|---|---|---|
| before 1 | 29 | 5 | 13.1 s | 157 | 293.7 | 722.0 | 1662 | 0.70 | 22.4 |
| before 2 | 17 | 4 | 7.6 s | 145 | 197.1 | 592.0 | 1322 | 1.01 | 23.7 |
| before 3 | 22 | 7 | 11.7 s | 126 | 238.5 | 865.7 | 1736 | 0.63 | 23.1 |
| after 1 | 1 | 0 | 0.3 s | 62 | 119.4 | 185.2 | 276 | 4.11 | 27.8 |
| after 2 | 1 | 0 | 0.3 s | 54 | 118.1 | 216.5 | 258 | 4.15 | 27.7 |
| after 3 | 2 | 0 | 0.7 s | 92 | 136.0 | 235.3 | 427 | 2.73 | 26.5 |

Log counters at the end of each run (cumulative since start, the session not just the scene):

| run | `MakeResident` calls / ms | mapped round trips / ms |
|---|---|---|
| before 1, 2, 3 | 160,000 / 50,514; 168,000 / 53,461; 87,000 / 24,909 | 63,400 / 8,337; 62,400 / 8,679; 65,200 / 9,343 |
| after 1, 2, 3 | 40,000 / 19,776; 39,000 / 17,930; 46,000 / 20,490 | 22,600 / 5,483; 22,200 / 5,241; 21,800 / 5,256 |

Memory (adapter counters, median / peak over the run): dedicated 5,131-5,298 / 5,271-5,436 MB
before, 5,107-5,228 / 5,211-5,339 MB after; shared (the PC's memory used by the card)
5,645-6,041 / 6,424-6,992 MB before, 6,777-7,075 / 7,222-7,567 MB after. Private bytes peak
19.1-19.8 GB before, 19.8-20.1 GB after. At the end of after-2 the blocks held 2,048 MB, 986 MB
of it free. The screenshots at the same points of the route show the same pictures.

**Verdict.** Kept. Frames of a quarter second or more fall from 17-29 per run to 1-2, frames of
half a second from 4-7 to none, the 0.1% low rises from 0.6-1.0 to 2.7-4.2 fps and the mean from
about 23 to 27 fps. The cost is about 1 GB more of the PC's memory used by the card (free space
inside the blocks). The `MakeResident` calls left (about 40,000) are mostly upload buffers, a
separate cost.
