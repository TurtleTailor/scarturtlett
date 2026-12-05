# 2026-12-02: memory held by the PC's texture blocks once the textures shrink (`VICTORY_PC_BLOCK_MB`)

**Hypothesis.** Textures in the PC's memory are cut from 64 MiB blocks (`pool/pc.rs`, the
change in `2026-12-02-pc-texture-blocks.md`). In the measured scene the blocks peaked at 32
blocks (2,048 MB, 112 MB free, 1,827 MB held by textures) and later held 915 MB of textures in
the same 32 blocks (1,094 MB free, 37 MB resting), with "0 given back": about 1 GB of the PC's
memory more than before the change. Two causes were suspected: (1) a placement that spreads
new pieces over the blocks, so that no block ever empties; (2) empty blocks that are not let
go promptly. Both were looked at in the code and replayed GPU-free.

**What the code does (read, then replayed).**

1. Placement. `Blocks::take` calls `Pool::take_ripe` with `NO_GROWTH`, whose `fullest` is off:
   a piece goes to the first block (lowest in the pool) with a place, at the lowest place in
   it. That already concentrates new pieces in the lowest blocks; the blocks above take
   nothing new while the lower ones have room. (`VICTORY_POOL_FULLEST` is the card pool's
   fullest-block-first, and upload blocks cut from the block with the least room.)
2. Release. `Pool::reclaim` runs at every cut (`rested`) and every second (`pc::sweep`): a
   piece that rested makes its range free, and a block that is then whole goes if more than
   two (or one, or none: `spares_for`) are empty. `given` is counted there. Nothing waits for
   anything else (test `an_emptied_block_beyond_the_spares_goes_at_the_next_cut`).
3. So "0 given back" is not a late release: no block was empty. A full block holds some 600
   pieces (64 MiB of pieces of 105 KB on average), and textures go at random, so when the live
   bytes fall to half every block still holds some 300 of them.

**Command** (GPU-free; the replay is two tests of `pool/pc.rs`):

```powershell
$env:CARGO_TARGET_DIR = "<a target folder of its own>"
cargo test -p scarturtlett-gpu --lib pool::pc::tests::t -- --nocapture --test-threads=1
```

`Churn` cuts pieces from the real `Blocks` (the real `Pool`, `Ranges`, `REST` of 2.5 s,
spares, sweep once a second) with a fixed seed: pieces of 64 KiB to 8 MiB (87% are 64 KiB;
105 KB on average, as the scene's 106 KB), one every 2 ms (the 480 a second the scene made)
until 1.8 GB are alive, a quarter of the time one random piece going meanwhile; then random
pieces are let go down to 0.9 GB; then one piece is cut as another goes, at random, at the
same rate (a texture then lives 19 s on average; a "turn" is about 9,000 pieces, 19 s). The readings
are the blocks and their bytes after the shrink. A second table has one texture in twenty of
those alive after the shrink stay for the whole of the scene.

**Result.** Blocks and MiB held for 900 MiB alive (peak: 1,800 MiB alive); seconds are since the
shrink. Nothing is emptied at the shrink in any way.

Textures go at random:

| | peak | 0 s | 37 s | 75 s | 113 s | 188 s |
|---|---|---|---|---|---|---|
| first fit by block, 64 MiB (shipped) | 29 / 1,856 | 29 / 1,856 | 29 / 1,856 | 29 / 1,856 | 26 / 1,664 | 20 / 1,280 |
| fullest block first, 64 MiB | 29 / 1,856 | 29 / 1,856 | 29 / 1,856 | 29 / 1,856 | 28 / 1,792 | 26 / 1,664 |
| first fit by block, 32 MiB | 58 / 1,856 | 58 / 1,856 | 58 / 1,856 | 58 / 1,856 | 46 / 1,472 | 36 / 1,152 |
| first fit by block, 16 MiB | 115 / 1,840 | 115 / 1,840 | 115 / 1,840 | 106 / 1,696 | 82 / 1,312 | 71 / 1,136 |
| first fit by block, 8 MiB (a texture over 4 MiB is not cut) | 230 / 1,840 | 230 / 1,840 | 230 / 1,840 | 190 / 1,520 | 148 / 1,184 | 136 / 1,088 |

(The 8 MiB row is read at 36, 72, 109 and 182 s: the textures too large for it are not cut.)
Given back by the last reading: 9, 3, 22, 45 and 95 blocks.

One texture in twenty stays:

| | 0 s | 75 s | 113 s | 188 s | given back |
|---|---|---|---|---|---|
| first fit by block, 64 MiB (shipped) | 29 / 1,856 | 29 / 1,856 | 29 / 1,856 | 29 / 1,856 | 0 |
| fullest block first, 64 MiB | 29 / 1,856 | 30 / 1,920 | 30 / 1,920 | 30 / 1,920 | 0 |
| first fit by block, 32 MiB | 58 / 1,856 | 58 / 1,856 | 58 / 1,856 | 58 / 1,856 | 0 |
| first fit by block, 16 MiB | 115 / 1,840 | 115 / 1,840 | 114 / 1,824 | 113 / 1,808 | 2 |
| first fit by block, 8 MiB | 230 / 1,840 | 221 / 1,768 | 216 / 1,728 | 214 / 1,712 | 16 |

Also tried in a throwaway copy of the allocator (a scratch program, six to eight seeds each, not kept in
the repository; the same churn, 64 MiB blocks, textures going at random, MiB held six turns,
about 110 s, after the shrink): the smallest free range that fits instead of the lowest 1,653 (against 1,653 for
the shipped), small pieces from the bottom of a block and pieces of 512 KiB and more from the
top 1,656 (against 1,656), blocks kept apart for pieces of 512 KiB and more 1,621 (and 1,312
against 1,259 sixteen turns, 300 s, after the shrink): none returns anything the first fit by
block does not.

**Verdict (a replay, not the title: frames and the title's own memory are not measured).**

- The placement already is the concentrating one; the fullest block first, the usual fix, holds
  more in every look at the textures going at random (up to 384 MiB more at 188 s) and is not
  used. The test says so (`the_churn_strands_blocks_and_only_smaller_blocks_return_some_of_them`).
- Release is prompt. Blocks go as soon as they are empty and rested (9 of 29 by 188 s in the
  first row); none is empty before that. With textures that stay, none goes at all.
- What is held is the textures' own thinning, and without moving textures (not done, by rule)
  only time and smaller blocks change it: blocks of 16 MiB held 9% less than blocks of 64 MiB
  75 s after the shrink, 21% less at 113 s and 11% less at 188 s when textures go at random,
  and 3% less when one in twenty stays; 8 MiB blocks 18% less, 29%, 15% and 8%.
  Nothing is returned in the first 37 s (two turns) by any placement or size.
- `VICTORY_PC_BLOCK_MB` (8 to 64, 64 unless set) is the only change that can return some of the
  memory, and the default is left at 64: no run of the title shows what more blocks cost, and
  the replay says they return nothing in the first minute. The new `by how full` part of the
  log line (blocks holding under a quarter, and the MB they hold) says which of the two
  pictures the title is in.

**Risks to look at in the title run.** A block is one allocation, made resident and mapped once,
however small: 16 MiB blocks are four times as many (115 against 29 made to reach the peak; the
replay makes none inline after it, but it does not run the thread that makes a block ahead),
each one `CreateHeap`, `MakeResident` and a copy waited for; if a block is late, the texture
that missed makes it on the frame. A texture of more than half a block is made one by one as
before, which is 32 MiB at 64, 16 at 32 and 8 at 16: the log line's `too large for a block`
counts them. The placement is unchanged, so the search under the pool's lock costs what it did.

**What to run.** The scene of `2026-12-02-pc-texture-blocks.md` three times each way, default
and `--set VICTORY_PC_BLOCK_MB=16` (and 32): frames of 250 ms and more, the `textures in the
PC's memory cut from blocks` line (blocks and MB at the end, `by how full`, `given back`, `too
large for a block`, blocks made and ahead) and the adapter's shared memory.

## Measured in the title: `VICTORY_PC_BLOCK_MB=16` (added after the simulation)

**Command.** The same measured `cell` route and settings as `2026-12-02-upload-blocks.md`, three runs
with `--set VICTORY_PC_BLOCK_MB=16` (`g3b16-1..3`) against the upload-blocks build at its default
of 64 MiB (`g2-1..3`). Pipelines warmed until a pass took under a minute; PresentMon 2.6.

**Result.**

| | frames >= 250 ms | >= 100 ms | p99.9 ms | mean fps | adapter shared MB, median | PC blocks at the end (MB, of them free) | blocks given back |
|---|---|---|---|---|---|---|---|
| 64 MiB (g2) | 3, 1, 0 | 101, 61, 56 | 203, 194, 181 | 27.0, 27.4, 28.3 | 6,877; 6,942; 7,084 | 1,984 (1,084 free) in run 1 | 0 |
| 16 MiB | 0, 1, 2 | 54, 50, 68 | 190, 194, 224 | 28.5, 28.5, 27.9 | 6,870; 6,935; 6,965 | 2,000 (1,062); 2,048 (1,097); 2,032 (1,083) | 5, 2, 1 |

The fullness histogram at the end of the 16 MiB runs: of about 127 blocks, 11-23 hold under a
quarter, 49-66 up to a half, 37-42 up to three quarters, 9-18 more. No "too large for a block"
texture and no block made for want of one; 119-124 of the ~130 blocks were made ahead of need.

**Verdict.** Refuted: smaller blocks do not give the PC's memory back in the title. The live
textures after the peak are spread over nearly every block, so a block of 16 MiB stays pinned as
a block of 64 MiB does, and the PC's memory held is the same (about 2 GB of blocks, half free).
Frames are the same within the run-to-run noise. The default stays at 64 MiB; the switch and the
histogram stay as a tool. Giving that memory back would need moving live textures out of
sparse blocks, which is not done.
