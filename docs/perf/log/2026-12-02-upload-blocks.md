# 2026-12-02: upload memory for lists cut from blocks (`VICTORY_UPLOAD_BLOCKS`)

**Hypothesis.** After the PC texture blocks (`2026-12-02-pc-texture-blocks.md`) a run of the
title still made some 40,000 synchronous `MakeResident` calls in 3 minutes (about 18-20 s) and some
22,000 `host::mapped` round trips (about 5 s). Part of them are upload buffers: scratch chunks of
lists (256 KiB and 4 MiB, kept for the next list only when one of exactly the same size was asked for,
and less than 128 MB of them), the zeros of new textures and levels, and title buffers copied into
textures, each an upload buffer of its own made resident when it was made. Cutting that memory
from blocks of 64 MiB made resident once, and giving ranges back to the block when the card is done
with them, takes those calls off the frame path. The change is behind `VICTORY_UPLOAD_BLOCKS` (on
unless `0`) so that the same scene can be run both ways.

## Which callers pay for `MakeResident` (read from the logs of the G1 runs)

`resident()` is called for every buffer and texture made not resident, and `mapped()` follows it
for every kind except upload buffers (`make_upload_buffer` only calls `resident`). So of the two
counters of the log, `resident - mapped` is the number of upload buffers (and the few depth twins),
and `mapped` is the number of shared buffers, card buffers and committed textures and blocks.
From the log of run `g1f-1` (the G1 build, `VICTORY_CARD_STEPS=2`, the `cell` route), read at the
times the counters were printed:

| time | resident calls (ms) | mapped calls (ms) | upload buffers (resident - mapped) |
|---|---|---|---|
| 08:09:36 (start of the load) | 6,000 (2,849) | 5,600 (894) | about 400 |
| 08:09:52 | 24,000 (12,743) | 11,400 (2,309) | 12,600 |
| 08:10:03 (end of the load) | 30,000 (14,940) | 14,600 (2,999) | 15,400 |
| 08:10:41 | 36,000 (18,058) | 19,400 (4,489) | 16,600 |
| end (08:11:41) | about 40,000 (19,776) | 22,400 (5,429) | about 17,600 |

- **Upload buffers: about 15,400 of the 17,600 were made in the 27 seconds of the load** (about 570 a
  second on average, about 800 a second at the peak, which is the "1,000 a second" that was seen),
  and about 2,200 in the 100 seconds of the scene after it (22 a second). At the 0.5 ms a call that
  all `MakeResident` calls average in this run that is some 7-8 s of the load (an estimate: the
  log has no time for them apart from the other kinds).
- **What the scene pays is mostly not upload buffers**: from 08:10:03 to the end `mapped` grew by
  7,800 and `resident` by 10,000, so about 78 a second were resident *and* mapped (shared buffers,
  card buffers, committed textures: the host copies of title memory and their card copies, 3,800
  copies in the card's memory by 08:09:57, and what the title maps afterwards), and about 22 a
  second upload buffers. Those are not cut from blocks by this change (their state is not one for
  good: a buffer the card writes in one list is read in another, `shared_buffer`/`uav_buffer`),
  and they are the larger part of the waits that are left in the scene.
- The alive counts say the chunks were not many but could be churned: 200-260 scratch chunks alive
  (73-291 MB) while the spare list stood at its limit (127 MB of 128) in the samples of 08:09:22 to
  08:09:47, so a reset past the limit freed chunks that the next list asked for again.
- The runs were made with `VICTORY_CARD_STEPS=2`: there `HostList::upload` (a title buffer
  copied into a texture) makes a *shared* buffer, which is resident and mapped, so the buffers of
  that path are in the `mapped` column, not the upload one, and stay one by one with this change
  (the buffer the card fills is a buffer of its own that shaders write). The scratch chunks, the
  zeros of new textures and levels, and every list upload with `VICTORY_CARD_STEPS` below 2 are cut
  from blocks.
- Older runs with the diagnostics counters (`diagmem-1`, `ctldiag-1`, 2026-12-01, before the PC
  blocks, a different route) counted 3,700 upload buffers (5.1 GB), 8,300 to 19,100 shared buffers and
  about 10,700 card buffers made in a whole run: the same order for the shared and card buffers,
  fewer uploads than the load of `g1f-1` shows, so the number depends on the route.

This attribution is read from counters that only separate upload buffers from the others by
subtraction. The change adds what separates all of them: the always-on log line `new memory waited
for, by the line that asked for it` (file and line of each caller of `resident`/`mapped` with its
calls and milliseconds; the buffers take the line of their own caller). The next run says exactly
which lines pay what.

## Micro-measurement (the cost of the creation, on the adapter)

**Command.**

```powershell
$env:CARGO_TARGET_DIR = "<a target folder of its own>"
cargo test -p scarturtlett-gpu --lib -- --ignored --nocapture --test-threads=1 pool::upload
```

The second test makes 600 upload buffers of 256 KiB one by one as `Host::make_upload_buffer` makes them
(`CreateCommittedResource` in the upload heap with `CREATE_NOT_RESIDENT`, `host::resident`, `Map`), then
600 ranges of the same size cut from blocks, timing each. RTX 3050 6 GB laptop, Windows 11, the
unoptimised `test` profile (the time is the driver's), no title running.

**Result** (three runs; the first test of the module also ran each time).

| | 600 in all | each | the longest |
|---|---|---|---|
| one by one, resident and mapped for the CPU each | 79-98 ms | 131-163 us | 0.5-1.2 ms |
| cut from blocks (3 blocks, each made inline: 10-13 ms) | 18-25 ms | 31-42 us | 9-13 ms (a block) |

`MakeResident` calls: 600 one by one, 3 from blocks. On the card, the first test checks that 300
ranges (some 38 MB) are cut from one block made resident and mapped once (counted), that the card
reads through a copy what the CPU wrote into every one, that ranges given back after the card
finished are cut again with other bytes without a block being made and read right, and that ranges
given back for a submission the card has not finished are not touched by what is cut meanwhile.

**Verdict.** A micro-measurement of the creation only, not a claim about frames. Cut from blocks, a
256 KiB range costs about a quarter of making the buffer, and a block (64 MiB, made resident, mapped
and zeroed by the system) costs 10-13 ms, which is why one is made ahead on a thread of its own
when the blocks run low (here the test fills them faster than a thread can follow). In the title a
`MakeResident` averaged 0.5 ms against 0.13 ms here (other threads, the card busy), so the saving
there should be larger per call. Whether the load gets shorter or the frames better is **not
measured**: no run of the title was made for this change. What to run: the same route and settings
twice, `--set VICTORY_UPLOAD_BLOCKS=0` and the default, and compare the `new memory waited for`
and `new card memory waited for until it is mapped` lines (totals), the new line `new memory waited
for, by the line that asked for it` (the lines of `host.rs` that took scratch chunks and uploads
should be gone from it), the new `upload memory cut from blocks` line (blocks held and in use,
ranges served, made one by one instead), the load time, and the frames of 250 ms and more.

**Risks to look at in that run.** The blocks hold their free parts: upload memory held can be
higher than the chunks it replaces (the old spare limit of 128 MB and 1 GiB is kept as empty blocks,
but a block with one range in it holds 64 MiB: the line says how much is free). A block made inline
is 10-13 ms on the thread that asked. Ranges are not zero when used again (every caller writes what
the card reads; the callers were read for it, none was run with the title). A range given back
while a submission is in the air waits for it, so memory in use can be a little higher than before
while flights are in the air (the line says how much waits).

## Measured in the title (added after the micro-measurement)

**Command.** The same measured `cell` route and settings as `2026-12-02-pc-texture-blocks.md`
(100 s of scene, pipelines warmed until a pass took under a minute, PresentMon 2.6 aligned by
QPC), three runs each way. Before: the PC-texture-blocks build (a00dcfc, runs `g1f-1..3`).
After: this branch (`g2-1..3`). The A/B is by build, not by `VICTORY_UPLOAD_BLOCKS=0`: those runs
use `VICTORY_CARD_STEPS=2`, where `=0` does not restore the old `zeros`/`card_writes` path (they
now take upload memory in both arms).

**Result.**

| run | frames >= 250 ms | >= 500 ms | >= 100 ms | p99 ms | p99.9 ms | longest ms | 0.1% low fps | mean fps | scene starts at (s) |
|---|---|---|---|---|---|---|---|---|---|
| before 1, 2, 3 | 1, 1, 2 | 0, 0, 0 | 62, 54, 92 | 119.4, 118.1, 136.0 | 185.2, 216.5, 235.3 | 276, 258, 427 | 4.11, 4.15, 2.73 | 27.8, 27.7, 26.5 | 63.9, 63.1, 60.9 |
| after 1, 2, 3 | 3, 1, 0 | 0, 0, 0 | 101, 61, 56 | 130.8, 122.5, 120.5 | 202.7, 193.6, 181.1 | 382, 313, 233 | 3.06, 3.69, 4.39 | 27.0, 27.4, 28.3 | 68.4, 62.5, 62.0 |

`MakeResident` calls since the start: 39,000-46,000 (17.9-20.5 s) before, 23,000 (12.1-13.9 s)
after; mapped round trips about 22,000 (5.2-6.1 s) both ways. The upload blocks held at most
5 blocks (320 MB, of which about 100 MB free) at the end of the scene. Adapter shared memory
median 6,777-7,075 MB before, 6,877-7,084 MB after; dedicated unchanged.

The new by-caller line names what still waits (after-2, whole session): `host.rs:8074` (shared
buffer of `HostList::upload` at card steps 2) 4,782 resident 2.6 s + mapped 2.0 s; `host.rs:8321`
1.9 s + 0.8 s; `shadow.rs:3146` 1.5 s + 1.2 s; `shadow.rs:508` 1.0 s + 0.4 s.

**Verdict.** Kept, neutral on frames. The upload buffers' residency work drops by about 40%
(about 6 s of synchronous calls a session, mostly in the load), with no measurable change in
the scene's frames or the load's length within the run-to-run noise, and about 100-300 MB more
of the PC's memory held by blocks. The residency left is shared and card buffers, outside this
change; since removing 6 s of it did not move the frames, it is not the next lever for the
long frames that remain.
