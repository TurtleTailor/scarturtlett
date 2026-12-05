# What a read of title memory costs the layer, and what it cost a frame

Date: 1 December 2026. The micro-benchmark below ran on the reference PC of `docs/perf/baseline.md`
(release build, one thread, other agents' builds running on the machine meanwhile, so absolute numbers
are rough; the ratios are what the entry rests on). The frame figures are not ours: they come from **a
real-title run by the controller, release build, D3D12 backend**, whose artefacts are title data and stay
outside the repository. Nothing from the title is copied here but rounded counts and times.

**Verdict: to be confirmed by the next run.** The micro-benchmark shows the host calls a read makes going
from two to none for private memory of the memory core's reservations, and the time of a 12-byte read going
from 1.6 us to 0.12 us on an idle thread. Whether a frame of the real title gets faster by the 4 seconds of
reads it spent depends on how its reads divide between the three kinds of memory, which the run did not
say: the counters this change adds to the frame's line (`n_mem_read_span`, `n_mem_read_pool`,
`n_mem_read_host`, `n_mem_read_validate`) will.

## Hypothesis

The title sends about 3,500 draws, 1,600 dispatches and 330 parts a frame once gameplay starts, and one
frame takes about 5 seconds. In the run the layer read title memory 295,000 to 313,000 times a frame
(about 100 reads a draw, 33 bytes on average) and those reads cost 4.1 to 4.3 seconds of a frame, 13 to 15
microseconds a read, while the host's GPU fence wait was 25 to 55 ms. The reads dominate. Hypothesis: the
cost is the two host calls each read makes for private memory (`VirtualQuery`, then `ReadProcessMemory`),
made with the process's address space contended by the title's own threads (the same call costs 1.6 us on
an idle thread), plus three allocations and a look at the physical page pool's table (its lock is taken
for writing by every page remap) per read. If a read of memory the memory core holds needs no host call and
no pool lookup, it costs the order of 0.1 us and the frame loses most of those seconds.

## Measured, before (the controller's run)

Per frame, from the lines of `frames.jsonl` of the 14 frames with 1,000 draws or more of one run (a run
of the controller; one run, one machine). Times are the sum of all threads.

| Phase | Per frame | Count | Per entry |
|---|---:|---:|---:|
| `translate` | 5,473 ms | 220 parts | 24.9 ms |
| `mem_read` (inside translate and the sweep and elsewhere) | 4,062 ms | 313,000 reads | 13.0 us |
| `dirty` (the take) | 322 ms | 220 | 1.46 ms |
| `sweep` | 267 ms | 220 | 1.21 ms |
| `buffers_head` | 205 ms | 220 | 0.93 ms |
| `landed` | 115 ms | 219 | 0.52 ms |
| `page_map` (inside the sweep) | 157 ms | 219 | 0.72 ms |
| `mem_write` | 387 ms | 13,200 writes | 29 us |
| `fence_wait` | 56 ms | | |

The task that asked for this change quoted a frame of 5 s with `mem_read` 4,331 ms for 295,740 reads,
`dirty` 395 ms, `sweep` 299 ms, `buffers_head` 266 ms and `landed` 177 ms: the same run, other frames.

## The change: reads of private memory with no host call

What a read did (`GuestMem::read`): cut the range into runs of 64 KiB blocks (a `Vec`, and for each block a
look at the pool's table under its mapping lock); allocated a scratch buffer; then read a run the pool does
not show with `VirtualQuery` (is it committed and readable?) and `ReadProcessMemory` (the copy a decommit
cannot turn into a fault). Two host calls and three allocations for 12 bytes.

What it does now, for memory inside a reservation of the memory core: a pin of the space (a read lock that
`decommit`, `release`, a commit and a `VirtualProtect` that cannot be read take for writing), a look at the
thread's eight spans, and a copy. A span is what the host said once about a stretch of the reservation
(committed, readable, private) and holds for as long as the space's epoch is the one it was made at; every
change that could end it moves the epoch while it holds the pin for writing, so it waits for a copy that is
running. The correctness argument and the tests are in `docs/memory-model.md` ("Pinned reads of private
memory"); pool pages keep the back views; memory the memory core does not hold keeps the host query and the
kernel copy.

## Micro-benchmark

`cargo test --release -p st-gpu --lib bench_a_read -- --ignored --nocapture`: 200,000 reads of 12 bytes
(`read_words::<3>`, as a descriptor record is read) walking a 1 MiB range, after 1,000 warm-up reads.

| Memory | Before | After |
|---|---:|---:|
| private memory of the table | 1,639 ns | 119 ns |
| pool pages | 288 ns | 270 ns |
| memory outside the table | 1,693 ns | 1,680 ns |

Host calls, counted by `GuestMem::read_stats` (asserted by the tests, not timed):
`a_thousand_reads_of_private_memory_cost_one_host_query_and_no_kernel_copy`: 1,002 reads of private memory
made 1 host query in all and no kernel copy (before: 2,004 host calls); pool pages made none, as before;
memory outside the table makes one query and one kernel copy a read, as before
(`memory_the_table_does_not_hold_is_read_with_a_host_query_and_a_kernel_copy_each_time`).

The numbers are those of an idle thread. In the real run the same two host calls cost 13 us because the
process's address space is not idle (the title's threads map, unmap, commit and query it, and the layer's own
remaps hold the pool's mapping lock for writing); a read from a span touches neither.

## The second change: a slot of a page map

`GpuSpace::page_map` (the descriptor sweep asks it for a whole heap every time the GPU's page table changed,
which the run's lines show is at nearly every part: `n_page_map` 219 a frame, 157 ms, 0.72 ms a call) decided
for every 64 KiB slot the table was silent about whether the process could read it with a host query and a
kernel copy of one byte, after a look at the pool. Hypothesis: that was the cost of the call, 2 host calls
a slot. It now asks `GuestMem::readable_at`, which answers from a span (no host call), says `Unmapped` for
memory of the table's reservations that no span vouches for (it is not committed, not readable, or shown by
the pool, which the page table lookup before it answered), and keeps the host query for memory the memory core
does not hold.

`cargo test --release -p st-gpu --lib bench_a_page_map -- --ignored --nocapture`, a page map of 256 slots of
committed private memory, 200 rounds: **18,303 ns a slot before, 44 ns now.** Counted by the tests of
`gpuspace.rs`: 16 slots answered from spans with no host read and one host query in all; a hole in a reservation
of the table answered with none; memory outside the table still costs the host query.

## The third change: the dirty-set take

The run took the tracker's dirty set once a part (220 takes a frame, 322 ms, 1.46 ms each): by design, the
head of each part must hear what the title wrote before the part runs, and the take is the same work for a
part as for a submission (a list is one part but for the cuts at memory-value waits), so it is not shared.
What a take costs besides re-arming the pages it reports is the walk over the regions the title registered.
`adapt` looked every region up by address (`BTreeMap::get_mut` for each, after building two vectors of the
region count): hypothesis, with tens of thousands of regions that is the 1.46 ms. It is not known that the
title has so many, and the frame's line did not say: it now carries the regions, the time a take works
and the time it waits for the take lock (`track_*`).

`cargo test --release -p st-mem --lib bench_a_clean_take -- --ignored --nocapture`, a take that finds
nothing, 300 takes after 20 warm-up takes, one idle thread:

| Regions | Before | After |
|---:|---:|---:|
| 1,000 | 20.7 us | 4.3 us |
| 10,000 | 368.5 us | 39.2 us |
| 40,000 | 1,719.8 us | 194.6 us |

The change is a walk of the regions and the sorted keys together (the keys come sorted, the regions are by
address and never overlap) and a skip of a guarded region that reported nothing and was not hot before. The
result is the same as before (`among_many_regions_each_is_judged_by_its_own_pages`, and the mode tests of the
tracker). The buffer the system fills for `GetWriteWatch` is made once a thread, not zeroed afresh for each
watched range.

**If the next run's `track_regions` is small** (hundreds), this change did not touch the cost: then
`track_take_wait_us` against `track_take_us` says whether a take waits for the take lock (the layer's writes
into tracked memory hold it for 29 us each, 13,000 a frame) or works, and `track_query_us` and
`track_rearm_us` say how much of the work is the host.

## Where the rest of a part's time goes (not measured by us)

After the reads, `translate` still spends about 1.4 s of the frame (5,473 ms less the 4,062 ms of reads, if all
of them are made inside it) that no phase explains. Four phases now split it by the kind of command
(`translate_draw`, `translate_barrier`, `translate_target`, `translate_copy`); what they do not cover
(viewports, scissors, bindings that only record, the walk) is the difference. This is instrumentation, not a
fix; the next run's lines say which of them it is.

## What each phase cost per draw and per part, in the run (before any of these changes)

The same 14 frames, averaged: 2,762 draws, 2,910 dispatches, 220 parts and 202 lists a frame, a frame of
6,578 ms (the controller's figure for the run is 5 s; these are the frames with 1,000 draws or more). Times
are the sum of all threads and nest. "Per draw" divides by the draws only.

| Phase | Per frame | Per draw | Per part | Entries a frame |
|---|---:|---:|---:|---:|
| `translate` | 5,473 ms | 1,982 us | 24.9 ms | 220 |
| `mem_read` (in translate, the sweep and elsewhere) | 4,062 ms | 1,471 us | 18.5 ms | 313,000 |
| `mem_write` | 387 ms | 140 us | 1.76 ms | 13,200 |
| `dirty` (the take) | 322 ms | 117 us | 1.47 ms | 220 |
| `sweep` | 267 ms | 97 us | 1.21 ms | 220 |
| `buffers_head` | 205 ms | 74 us | 0.93 ms | 220 |
| `page_map` (in the sweep) | 157 ms | 57 us | 0.71 ms | 219 |
| `landed` | 115 ms | 42 us | 0.52 ms | 219 |
| `fence_wait` (the host GPU) | 56 ms | 20 us | 0.25 ms | 219 |
| `resource_lookup` | 44 ms | 16 us | 0.20 ms | 186,000 |
| `textures_head` | 33 ms | 12 us | 0.15 ms | 220 |
| `ledger` | 8 ms | 3 us | 38 us | 219 |
| `execute`, `pool_take`, `engine_signal` | 5 ms each | 2 us | 24 us | |
| `record_body`, `close`, `engine_present` | 2 to 3.5 ms | 1 us | 10 to 16 us | |

Also in the run: 113 reads and 4.8 writes a draw, 33 bytes a read, 67 resource lookups a draw (2.7 index
entries each); `engine_lock_wait` 6,348 ms in 95 waits and `engine_remap` 6,349 ms in 42 (the title's threads
wait for the engine's line while a part is translated: a remap of pages waits about 150 ms each), which is
the same seconds seen from the title's side. The host GPU is not the cost: `fence_wait` is 56 ms.

What the changes should leave, as hypotheses for the next run: `mem_read` 4,062 ms to the order of
40 to 60 ms if the reads are of the memory core's reservations (313,000 reads at 0.12 to 0.2 us), more by
the share that is not (`n_mem_read_host`); `page_map` 157 ms to a few ms; `dirty` by the walk of the regions
(unknown how much: `track_regions`); `translate` to about 1.4 s, split by the four new phases. Every number
here is to be confirmed by the run.

## What this does not decide

- How many of the title's reads are of memory outside the table (the layer's own upload blocks, the title's
  heap, its stack). They keep the slow path. The next run's `n_mem_read_host` says.
- The writes (`mem_write`, 387 ms a frame, 29 us each): `with_private_range` takes the tracker's take lock,
  asks the host about the range and opens and closes guards. Not changed here.
- That the title's own calls to the host's `VirtualProtect` or `VirtualAlloc` on memory of its reservations,
  if it makes them, go through the memory core (the exports route `VirtualFree` and `VirtualProtect`; a
  commit made by the host's `VirtualAlloc` directly would not be held off).
