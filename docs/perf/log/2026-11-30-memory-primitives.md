# Memory primitives on the reference PC (`probe mem`)

Date: 29 November 2026 (the runs and the commits of this entry are of that day; the file name carries 2026-11-30, the date of the plan that asked for it, and is kept because other documents and code comments cite it). Machine as in `docs/perf/baseline.md`: i5-13450HX (16 logical processors), 32 GB of RAM,
RTX 3050 6GB Laptop (local budget 5233 MB), Windows 11 build 26200, on AC power. No process named `victory.exe` was
running and nothing else heavy was; 21146 MB of physical memory were available and 20530 MB of system commit were free
at the start. Tool: `scarturtlett probe mem`, release build of the tree that became commit `5a03a82` (the only later
difference is a test expectation). No game was involved. `MB` is a mebibyte and `GB/s` is 2^30 bytes per second, as in
`docs/perf/method.md`.

This entry measures the memory primitives of `st-mem` (spec section 5.6) one by one, turns each number into a cost per
frame under stated assumptions, and gives a verdict per primitive. It says nothing about the GPU translator, which does
not exist yet, and nothing about a frame of the real title: the counts per frame are assumptions, marked as such.

## Verdicts

**Every `fits` here is conditional on placeholders:** the assumptions A2 to A8 below (counts per frame that only the first census in M4 can replace) and, for the mode switch of the tracker, the streak of 3 hot takes (`PROMOTE_TAKES = 3`), which has no measurement behind it. Do not quote this table without this line.

| # | Primitive | Headline number (run 1, medians) | Verdict |
|---|---|---|---|
| 1 | `take_dirty`, OS write watch, nothing written | 0.77 ms per GiB tracked; 6.15 ms over 8 GiB | too slow as designed |
| 2 | `take_dirty`, 4 KiB guards, nothing written | 1.1 us per GiB; 8.9 us over 8 GiB | fits the frame budget |
| 3 | Guard fault per first write | 1.9 us (1 thread); 3.4 us, 0.9 us of wall time per fault (8 threads) | too slow as designed |
| 4 | Whole 64 KiB page filled under 16 guards | 36.9 us against 3.7 us open (10 times) | too slow as designed |
| 5 | Alias map of a tracked page | reports 16 keys per page (512 per 2 MiB), 21 us to take | too slow as designed |
| 6 | `map` / `unmap` of pool pages | 64 KiB: 1.5 / 1.4 us; 2 MiB: 2.4 / 1.9 us | fits the frame budget |
| 7 | Back-view copy | read 25.3 / 19.9 / 16.1 GB/s, write 16.0 / 17.0 / 14.5 GB/s (4 KiB / 64 KiB / 1 MiB) | fits the frame budget |
| 8 | Ledger `observe_cpu_write` | 19.6 ns hot key, 44.6 ns random, 84.8 ns with 8 threads | fits the frame budget |
| 9 | Budget authority, its own work | `touch` 88 ns, `admit` 13 ns | fits the frame budget |
| 10 | Budget authority, source asked on every call | 22.0 to 22.9 us per call | too slow as designed |
| 11 | Video memory the driver holds unregistered | 12.0 MB after device, queues and one buffer | unclear |
| 12 | CPU writes into an ordinary upload heap | 44.3 / 40.8 / 17.0 GB/s (4 KiB / 64 KiB / 64 MiB) | fits the frame budget |
| 13 | CPU writes into a GPU upload heap | GPU busy 9.96 GB/s; GPU idle 1.33 GB/s | unclear |

What to do about every `too slow` and `unclear` row is in the section "What each verdict asks for".

## How a verdict is decided

The target is 30 frames per second (spec section 2, "the target direction, not a promise"): a frame is 33.3 ms. The two best layers
measured in the baseline run at 62.8 to 100.8 ms per frame, so one millisecond of memory-layer work is 3% of the target
frame and 1 to 1.6% of what exists today. The spec's own figure for the CPU side is 31 to 36 ms of preparation per frame
(principle 6), so a primitive has to be small next to that.

- **fits the frame budget**: at most 1.0 ms per frame at the stated assumption, and at most 3.3 ms (10% of a frame) if the
  count behind it is three times higher.
- **too slow as designed**: more than 1.0 ms per frame at the stated assumption.
- **unclear**: at most 1.0 ms at the assumption but more than 3.3 ms at three times the count, or a factor that the run did
  not measure could move the answer by more than three times (a GPU power state, a number only a real frame gives).

The cost of a primitive is the median of run 1. Where run 2 was worse the worse figure is used for the verdict and both are
shown.

## Command and runs

```
cargo run --release -p scarturtlett -- probe mem --gb 8 > <bench>\probe-mem.md
```

`--gb 8` and not the default 2, because the ruling for this task asks for the clean take over 1, 4 and 8 GiB; the probe's
own rule allows it (8 GiB is under half of 21146 MB, and 20530 MB of commit minus 8 GiB leaves 12.3 GiB, over the 4 GiB it
insists on). The run takes 31 s. Files in the measurement root `<bench>`: `probe-mem.md` (run 1, the one used below),
`probe-mem-run2.md` (the same command a minute later) and `probe-mem-gb1.md` (`--gb 1`, for the pool-page rows).

Run 2 agrees with run 1 on every row that does not depend on memory bandwidth or on the system's page bookkeeping: the
write-watch take (766.0 us per GiB in both), the guard take over clean memory (8.9 and 8.8 us), the guard fault (1.9 us in
both), the map and unmap rows (within 0.3 us, except the allocation of 2 MiB, 5.4 against 3.9 us, and the scatter, 47.8
against 44.6 us), the upload-heap rows (within 7%), the GPU rows with the GPU idle (within 1%) and with it busy at 4 KiB
(within 2%), and the driver baseline (12.0 MB in both). It was slower on the memory-bound rows by up to a quarter (back-view read of 64 KiB at 14.7 against 19.9
GB/s; the ledger at 77.2 ns against 46.3 ns for sequential keys; the DXGI calls at 23 to 24 us against 22
us; the GPU-busy rows of 64 KiB and 64 MiB at 8.3 and 7.9 GB/s against 9.9 and 10.0) and on the re-arm of guards (see
row 3). The verdicts hold on either run. Every statistic is over the repetition count
in the table of `probe-mem.md`; with 10 rounds the p95 is the largest round.

The probe checks what it measures and flags a mismatch in the table. In both runs no row was flagged: every take reported
exactly the pages written, every guard fault was counted once (81920 faults for 81920 first writes), and every `map` left
the pages shown.

## Hypotheses

| # | Hypothesis (before the run) | From | Outcome |
|---|---|---|---|
| 1 | A write-watch query costs about 1 ms per GiB it walks | the reference layer's own notes: 5 to 9 GB walked per frame cost 6.5 to 11 ms (1.2 ms per GB) | confirmed, lower: 0.77 ms per GiB (0.72 ms per 10^9 bytes) |
| 2 | A guard fault costs 1 to 2 us in the new design | Task 7 report: about 0.35 us for the protection call plus the exception; the reference layer's notes put a protection change at about 5 us | confirmed: 1.9 us |
| 3 | A 64 KiB page filled under 16 guards costs 16 faults | Task 7 concern 2 | confirmed: 16 guards cost 33.2 us more than an open page (2.1 us each) |
| 4 | An alias map makes the tracker report all 16 keys of every page | Task 7 deviations and concern 3 | confirmed: 16 per page, 512 for 32 pages |
| 5 | `map` and `unmap` are a few microseconds each | the reference layer averaged 45 and 93 us per call under contention (see row 6) | confirmed: 1.4 to 2.9 us |
| 6 | A back-view copy runs at memcpy speed | Task 5 design | confirmed within 12% |
| 7 | `observe_cpu_write` takes tens of nanoseconds | Task 6 design (one read lock, one compare-and-swap) | confirmed: 20 to 85 ns |
| 8 | The authority is cheap on a cached source and costs what the source costs otherwise | Task 8 design (the budget is read on every call) | the source costs 22 us |
| 9 | An idle process holds about 688 MB of video memory (13% of the budget) | Task 8 report, decision 1 | **refuted**: 12.0 MB |
| 10 | The CPU writes into a GPU upload heap at 10 GB/s or more | the research report's measurement on another PC (10.4 GB/s) | confirmed with the GPU busy (9.96); **refuted** with it idle (1.33) |

## Assumptions behind the per-frame figures

Nothing in the repository counts these per frame yet. They are taken from the baseline, the spec and the local research
notes (outside the repository, where each figure is marked as measured locally or reported by the community) and are
replaced by the first census in M4.

| # | Assumption | Source |
|---|---|---|
| A1 | frame of 33.3 ms; verdict lines at 1.0 and 3.3 ms | spec section 2; this entry |
| A2 | tracked private memory G = 3.1 GiB; takes per frame S = 1 (best case) or 4 (one per submission; the spec has one fence per submission and up to three in flight but gives no count per frame) | the community's measurement of the reference layer's write-watch query: 3.1 GB asked, 22 MB found, 6 to 7 ms per frame; S = 4 is an assumption |
| A3 | pages of 4 KiB written by the title per frame: W = 590 (low), 3545 (middle), 5632 (high) | low: the reference layer's notes counted 590 write faults a frame at 64 KiB blocks, so at least 590 pages; high: the community's 22 MB found written; middle: an estimate that a third of the 590 blocks are the title's own copies of whole 64 KiB blocks (197 x 16 pages) and the rest single stores (393 x 1) |
| A4 | maps over tracked pages per frame M = 104, unmaps 81 (three times that in the sensitivity) | the reference layer's notes: 445503 maps and 349175 unmaps in 143 s of a streaming run, 3115 and 2442 a second, at 30 frames a second |
| A5 | ring bytes per frame R = 4 MiB (9 MiB as the upper end) | the research report: 4500 draws with a few constant ranges of a few hundred bytes each are "single-digit MB" a frame |
| A6 | bytes the CPU writes that the GPU copy needs per frame D = 22 MB (5632 pages) | as A3, high |
| A7 | 5000 `touch` calls and 104 `admit` calls on the authority per frame, one `pressure` and one `snapshot` | `touch`: one per draw (baseline bands: 4.5 to 6.5k draws); `admit`: one per map (A4) |
| A8 | 11264 `observe_cpu_write` calls per frame (one per reported page and one per page the layer itself journals) | A3, high, twice |

## Results by primitive

### 1. `take_dirty` with the OS write watch (section 1 of the run)

Over private memory of which every page is resident (written once before tracking starts; the probe makes it so on
purpose, see "Found while measuring").

| Tracked | Written | Take, median (min / p95) | Reported |
|---|---|---|---|
| 1 GiB | 0% | 766.0 us (704.9 / 821.8) | 0 |
| 4 GiB | 0% | 3.06 ms (2.90 / 3.19) | 0 |
| 8 GiB | 0% | 6.15 ms (5.87 / 6.41) | 0 |
| 8 GiB | 1%, 20972 pages | 9.09 ms (8.91 / 13.43) | 20972 |
| 8 GiB | 10%, 209716 pages | 29.17 ms (28.34 / 30.49) | 209716 |

The clean take is linear in the memory tracked: 0.766 ms per GiB (0.766, 0.765 and 0.769 at 1, 4 and 8 GiB; run 2:
0.766, 0.793, 0.765). Each page found adds 110 ns (10%) to 140 ns (1%) to the take (run 2: 108 and 154 ns), and its first
write costs the writer 391 to 432 ns (a soft fault inside the system, no exception).

Per frame (A2, A3): one take over 3.1 GiB walks 3.1 x 0.766 = 2.4 ms; the pages found add 5632 x 110 to 154 ns = 0.6 to
0.9 ms, so 3.0 to 3.2 ms with S = 1, against 2.4 ms at 590 pages. With S = 4 the walk alone is 4 x 2.4 = 9.5 ms. That is
more than 1 ms at every assumption: **too slow as designed**. The reference layer's own figure (1.2 ms per GB) is the same
order, so the new tracker does not make the walk cheaper; it only avoids asking about memory that nobody reads. The
community's 6 to 7 ms for 3.1 GB (145 calls, another PC) is 2 to 3 times the 3.0 to 3.2 ms computed here, so these
figures may understate what a real frame pays.

### 2. `take_dirty` with 4 KiB guards over clean memory

1.70 us over 1 GiB, 4.30 us over 4 GiB, 8.90 us over 8 GiB (run 2: 1.70, 4.20, 8.80): about 1.1 us per GiB, it scans a
bitmap and makes no system call. With S = 4 over 3.1 GiB: 4 x 3.1 x 1.1 = 14 us. **fits the frame budget** for the part
that is paid when nothing was written. What is paid when something was written is in rows 3 and 4.

### 3. Guard faults (sections 1 and 2)

| Case | Median | p95 | Max | Wall per fault |
|---|---|---|---|---|
| 16384 first writes on pool pages, 1 thread | 1.90 us | 2.10 us | 28.2 us | 2.00 us |
| same, 8 threads on separate pages | 3.40 us | 16.9 us | 983.9 us | 894 ns |
| same, run 2: 1 thread / 8 threads | 1.90 / 4.80 us | 2.10 / 23.4 us | 15.2 us / 1.74 ms | 2.01 us / 1.17 us |
| first write to a guarded page of private memory | 2.03 us (2.00 at 10%) | | | |

Putting a guard back costs, per key reported by the take: 140 to 149 ns when the pages are adjacent (16384 keys of a pool
range in one call: 2.29 and 2.44 ms), 683 to 855 ns when they are isolated (20972 keys 100 pages apart: 17.93 ms; 209716
keys 10 apart: 143.2 ms, min 103.9 ms; run 2: 16.07 and 169.8 ms). An unrecorded observation, not a result (a scratch check of which no run is kept): 2 GiB with 14 rounds gave 496 ns
per isolated key and no growth from round to round, so the spread looks like the system's and not a leak; nothing in the verdicts rests on it.

Per frame, guards only (A3), fault 1.9 us plus re-arm 0.14 to 0.86 us:

| Written pages | Faults | Re-arm | Total |
|---|---|---|---|
| 590 | 1.12 ms | 0.08 to 0.50 ms | 1.2 to 1.6 ms |
| 3545 | 6.7 ms | 0.5 to 3.0 ms | 7.2 to 9.8 ms |
| 5632 | 10.7 ms | 0.8 to 4.8 ms | 11.5 to 15.5 ms |

Even the lowest assumption is above 1 ms, and the fault is paid by the title's thread while the re-arm is paid by the
layer's. With eight threads faulting the median grows but the wall time per fault falls to 0.7 to 1.2 us, so spreading the
faults over threads saves about half. **too slow as designed.**

Where the break-even with the write watch lies (G = 3.1 GiB, S = 1): the watch costs 2.4 ms plus 0.55 us a page (first
write and take together), the guards 2.0 to 2.8 us a page, so the guards are cheaper only below about 1074 to 1588 written
pages (4 to 6 MiB) per take. The OS write watch applies only to private memory; the pool's section views have no write
watch, so for pool pages guards are the only way and rows 3 and 4 apply in full.

### 4. A whole 64 KiB page filled under 16 guards (section 2)

One copy of 64 KiB into a pool page, every 4 KiB of it guarded, 1024 pages per round, 5 rounds:

| Copy | Median (min / p95) |
|---|---|
| into a guarded page | 36.9 us (35.5 / 40.5); run 2: 40.7 us (37.7 / 58.9) |
| the same copy into an open page | 3.7 us (3.1 / 4.2); run 2: 4.0 us |

The 16 faults add 33.2 us (run 2: 36.7), 2.1 us each (2.3): the fill is 10 times slower, 0.59 to 0.65 ms per MiB filled.
The tracker offers 4 KiB guards only (`guard_bytes` is 4096), so **one fault per 64 KiB was not measured**, as the ruling
says. An estimate from measured parts, not a measurement: with a hook that opens the whole block at the second fault of a
sequential fill, a page would cost 2 faults (3.8 us) + one protection call (about 0.4 us, a guess from the 0.35 us in the
Task 7 report) + the copy (3.7 to 4.0 us), about 8 us; for the 197 blocks a frame that the title fills itself (A3) that is
about 6 ms less than the 7.3 to 8.0 ms the guards cost (197 x 36.9 to 40.7 us). **too slow as designed.**

### 5. Mapping an alias of a tracked page (section 3)

| Pages of the alias | Keys reported after the alias map | After mapping the same pages in place | After the alias is unmapped | Take after the alias map (median) |
|---|---|---|---|---|
| 1 | 16 | 16 | 0 | 20.9 us (21.5 in run 2) |
| 32 (2 MiB) | 512 | 512 | 0 | 365.1 us (380.6) |

Nothing was written. Every key is a 4 KiB page the tracker assumes changed because the new view's history is unknown, and
each costs 1.31 us (1 page) or 0.71 us (32 pages) to take, and 4 KiB of copying to the GPU later. The map itself takes 1.5
us (row 6): the take after it costs 14 times as much.

Per frame (A4): 104 maps over tracked pages give 1664 keys, 1.2 to 2.2 ms of take and 6.5 MiB to copy (0.6 ms at 10 GB/s);
at three times the maps, 3.5 to 6.5 ms and 19.5 MiB. More than 1 ms at the assumption: **too slow as designed**.

### 6. `map` and `unmap` (section 4)

| Operation | 64 KiB | 2 MiB |
|---|---|---|
| `allocate` | 1.9 us | 3.9 us |
| first `map` of new pages (commits them) | 2.2 us | 12.8 us |
| `map` of committed pages | 1.5 us | 2.4 us |
| `map` over a range already mapped (includes the unmap) | 2.8 us | 4.25 us |
| `unmap` | 1.4 us | 1.9 us |
| `map_scatter`, 32 single pages | | 44.6 us (1.4 us a page) |

Run 2 is within 0.3 us on the `map` and `unmap` rows, and 13.5 us for the first `map` of 2 MiB, 5.4 us for `allocate` of 2 MiB and
47.8 us for the scatter. Per frame (A4): 104 maps and 81 unmaps cost
104 x 1.5 + 81 x 1.4 = 0.27 ms at best and 104 x 2.9 + 81 x 1.9 = 0.46 ms with every map over a mapped range; at three
times the count 0.8 to 1.4 ms. **fits the frame budget.** What it does not say: these are single-thread calls with no
other thread changing protections. The reference layer averaged 45 us per map and 93 us per unmap in its own streaming run,
which its notes put down to every protection change in the process queueing behind the others (the address-space lock).
At 3500 faults a frame (row 3) the protection calls would hold that lock for about 3500 x 0.35 us = 1.2 ms (the 0.35 us is
the Task 7 report's, not measured here), a small share, but no run here measured a map under that load.

### 7. Back-view copies (section 5)

| Block | Read | Write | `memcpy` read / write for reference | Back view against `memcpy` |
|---|---|---|---|---|
| 4 KiB | 151 ns, 25.3 GB/s | 238 ns, 16.0 GB/s | 135 ns / 245 ns | +16 ns read, -7 ns write |
| 64 KiB | 3.06 us, 19.9 GB/s | 3.59 us, 17.0 GB/s | 2.80 us / 3.73 us | +0.26 us read, -0.14 us write |
| 1 MiB | 60.9 us, 16.1 GB/s | 67.6 us, 14.5 GB/s | 56.8 us / 64.6 us | +4.0 us read, +3.0 us write |

The back view costs at most 12% over a plain `memcpy` (16 ns a call at 4 KiB, 0.26 us at 64 KiB); the rest is memory
bandwidth. Run 2 was slower in absolute terms (64 KiB read 14.7 GB/s, 1 MiB read 11.8 GB/s) and the same relative to its
own `memcpy`. Per frame: the layer copies R + D = 4 + 21 = 25 MiB (A5, A6; 26 with the 9 MiB ring bound) through back views,
in about 416 calls of 64 KiB, so the back view's own overhead is 416 x 0.26 us = 0.11 ms; copying that much costs 1.6 ms
at run 1's 16.1 GB/s and 2.2 ms at run 2's 11.8 GB/s on one thread, which is the cost of the bytes and not of the
primitive. **fits the frame budget** for the primitive; the 26 MiB is a design cost to keep in view (more threads divide it).

### 8. Ledger `observe_cpu_write` (section 6)

| Pattern (ledger of 1048576 pages) | Median (p95) |
|---|---|
| one hot key | 19.6 ns (20.1) |
| sequential keys | 46.3 ns (49.4) |
| random keys | 44.6 ns (46.4) |
| key not in the ledger | 16.6 ns (17.2) |
| random keys, 8 threads at once | 84.8 ns (149), max 294 ns |

Run 2: 24.0, 77.2, 67.9, 19.0 and 126 ns. Per frame (A8): 11264 calls cost 0.50 ms (run 2: 0.76) on one thread and 0.96 to
1.4 ms of thread time if eight threads share them, which is about 0.12 to 0.18 ms of wall time. At three times the calls
1.5 to 2.3 ms on one thread. **fits the frame budget.**

### 9 and 10. Budget authority (section 7)

| Call | Source with fixed numbers | Real source (DXGI and the commit counters) |
|---|---|---|
| `touch` | 87.8 ns | |
| `admit`, mirror tile | 12.6 ns | 21.98 us |
| `admit`, staging | 13.1 ns | 22.28 us |
| `pressure`, nothing to evict | 12.9 ns | 22.94 us |
| `snapshot` | | 22.06 us |

Run 2: 91.4 ns for `touch`, 13.2 ns for `admit` with the fixed source and 23.4 to 24.2 us with the real one. The authority
does almost nothing by itself; every call that reads the budget pays a system call that takes 22 us, 1700 times the
authority's own work. Per frame (A7): 5000 `touch` calls cost 0.44 ms (0.46 in run 2), fits; 104 `admit` calls cost 1.4
us with fixed numbers and 104 x 22.0 to 24.2 us = 2.3 to 2.5 ms with the real source (6.9 to 7.6 ms at 312). Row 9,
the authority's own work: **fits the frame budget.** Row 10, as built: **too slow as designed.**

### 11. Video memory the driver holds that nobody registered (section 8)

| Step | DXGI `CurrentUsage` | Registered | Not registered |
|---|---|---|---|
| no device yet (DXGI adapter only) | 0.0 MB | 0.0 | 0.0 |
| after the budget source is made (it makes and drops a device per adapter) | 0.0 | 0.0 | 0.0 |
| device and two queues | 12.0 | 0.0 | 12.0 |
| plus one 64 KiB buffer registered with the authority | 12.1 | 0.1 | 12.0 |
| after one command list has run on the buffer | 12.1 | 0.1 | 12.0 |

Budget 5233 MB, line 4709 MB, so the line leaves 524 MB unregistered; 12.0 MB is 2.3% of that. Hypothesis 9 (688 MB, 13%
of the budget, in the Task 8 report) does not reproduce in this sequence; where that figure came from is not known. This is
the floor: a device with no pipelines, no descriptor heaps, no swap chain and no upscaler. The line was chosen at 90% so
that this margin covers the driver; whether it does for a running layer is not answered. **unclear.**

### 12 and 13. CPU writes into upload memory (section 9)

| Target | 4 KiB | 64 KiB | 64 MiB |
|---|---|---|---|
| system memory (reference) | 15.5 GB/s | 16.7 GB/s | 17.2 GB/s |
| ordinary upload heap | 44.3 GB/s | 40.8 GB/s | 17.0 GB/s |
| GPU upload heap, GPU idle | 1.33 GB/s | 1.34 GB/s | 1.33 GB/s |
| GPU upload heap, GPU busy | 9.96 GB/s | 9.88 GB/s | 9.99 GB/s |

The 64 MiB rows are bound by reading the 64 MiB source from memory as well as writing (about 17 GB/s in all three
non-GPU rows); the small blocks come from the cache. A system-memory write is slower than an upload-heap write at small
blocks because plain memory reads the line before it writes it. In the GPU upload rows the same code and the same buffer
run at 1.33 GB/s with the GPU left idle for 8 s and 9.96 GB/s while a second device keeps its copy engine busy. A
scratch check made while writing the probe, not kept (an unrecorded observation, not a result), showed the fast rate for a few seconds after the device is made (the same 10
GB/s for `memcpy`, 8-byte stores, 16-byte non-temporal stores and 32-byte stores) and the slow rate of `memcpy` from about
5 s of idleness on, for good, at every block size. What the idle and busy rows above show is the result: the same code reaches both rates, so it is a property of the GPU's
power state or of the PCIe link, not of the copy loop. Run 2: 1.33 with the GPU idle; with it busy 9.76 at 4 KiB and 8.3
and 7.9 at 64 KiB and 64 MiB, with a heavy tail (p95 56.8 us at 64 KiB).

Per frame (A5), ring of 4 MiB, 9 MiB as the upper end:

| Ring placement | 4 MiB | 9 MiB |
|---|---|---|
| ordinary upload heap (40.8 GB/s from cache, 17.0 GB/s from RAM) | 0.10 to 0.23 ms | 0.22 to 0.52 ms |
| GPU upload heap, GPU busy (9.96; run 2: 7.87) | 0.39 to 0.50 ms | 0.88 to 1.1 ms |
| GPU upload heap, GPU idle (1.33) | 2.9 ms | 6.6 ms |

Row 12 (ordinary upload heap): **fits the frame budget.** Row 13 (GPU upload heap): it fits while the GPU works and does
not when it is idle, and which state a frame sees is not known: **unclear.**

## What each verdict asks for

**1. Write-watch take: too slow as designed.** Design change: `Tracker::take_dirty` walks every watched range; it should
take the list of ranges the submission binds (the planning pass knows them) and walk only those, at 0.77 ms per GiB bound
instead of per GiB tracked, and the layer should not take more than once per frame over the same range. A second change,
in the placement of classes: memory the title writes rarely goes to guards (row 2, 1.1 us per GiB), memory it writes
often stays on the watch; the break-even is about 1000 to 1600 pages per take at 3.1 GiB. Test idea: a tracker with two
watched ranges, one bound and one not, must not call `GetWriteWatch` on the unbound one (count `stats().queries`).
Follow-up measurement: submissions per frame and bytes bound per submission, from the M4 submission-shape census.

**3 and 4. Guard faults and fills: too slow as designed.** Design change: promote on a sequential fill. When a guard
fault hits a 64 KiB block whose previous 4 KiB page is already dirty in this frame, open the rest of the block with one
protection call and mark its 16 keys; the handler already knows the block (the slot) and the dirty bits, so it stays
lock-free. A block that faults every frame can then stop being guarded (the adaptive policy the research notes name).
Test idea: a 64 KiB copy into a guarded page must cause 2 faults, not 16, and the take must report exactly 16 keys; a
single store into another block must still report 1 key. Expected effect from the arithmetic above (an estimate): the fill
falls from 36.9 us to about 8 us. Follow-up measurement: a census of faults per 64 KiB block per frame (the research notes'
fault-offset census; it is not among the spec's probes yet) to find how many blocks are sequential fills, which is the one number that moves these rows from 1 to
15 ms.

**5. Alias map: too slow as designed.** Design change: a new view of a tracked page is mapped read-write and unguarded, so
the pool tells the tracker to mark all its keys dirty; guard the new view at map time instead (one protection call, about
0.35 us, on top of the 1.5 us map) and mark nothing, because the page's contents did not change and the dirty bits belong
to the physical page. Test idea: after an alias of a clean tracked page is mapped, `take_dirty` reports no key; a write
through the alias is then reported once, keyed by the physical page. Follow-up measurement: maps per frame over tracked
pages, from the census.

**10. Authority asking the system on every call: too slow as designed.** Design change: the source is read once per frame
(and on the system's budget-change notification) and `admit`, `pressure` and `snapshot` work on the cached figures; the
authority already reads "the budget moves" as a reason to look often, and once per frame is often. Test idea: an authority
over a counting source, 1000 `admit` calls between two frame ticks, must call the source once. Follow-up measurement:
`admit` with the cached source, expected near the 13 ns of the fixed-source row.

**11. Driver baseline: unclear.** Follow-up measurement: the M4 metrics already name "VRAM per class against the budget";
record `CurrentUsage` minus the registered total every frame from the first frame of a replay, so that the unregistered
figure of a running layer (pipelines, descriptor heaps, swap chain, upscaler) is known before the 90% line is trusted. Until
then the 524 MB margin is a hope, of which 12 MB is accounted for.

**13. GPU upload heap: unclear.** Design change: do not fix the ring's placement at start-up; measure the write rate
of the ring (a 4 MiB write takes 0.4 ms busy and 2.9 ms idle, so one is enough) and use the ordinary upload heap when it
falls under a threshold between the two measured states (4 GB/s as a start), letting the GPU read the constants over the
bus. Follow-up measurements: (1) a synthetic test in the spirit of the research notes' three-way constants test that
reads the same constants from a ring in a GPU upload heap and from one in an ordinary heap and times the GPU side, since
the CPU side alone cannot decide; (2) the write rate with the GPU at partial load
(30% duty), to see where between busy and idle the link drops.

## Found while measuring

- **Page tables change the cost of a write-watch take.** A first version of the probe left the tracked memory untouched
  and measured the clean take at 402 us per GiB (1 GiB) and 1.62 ms (4 GiB), against 766 us and 3.06 ms once every page
  was written first. That output was replaced when the probe was changed (it is not kept, so these figures are unrecorded observations, not results); the probe now makes the memory
  resident before tracking starts, as the memory of a running title is, and a test (`make_resident_puts_every_page_in_the_working_set`)
  holds it. The takes above are the resident case.
- **The GPU upload heap has two speeds** (row 13); a measurement of it that does not say what the GPU was doing is not
  a measurement.
- **A copy loop can be removed by the compiler.** A scratch version of the GPU upload check wrote the same 4 MiB to the
  same place five times and reported 235 GB/s; the compiler had merged the writes. The probe varies the target of every
  call and routes the source through `black_box`; a scratch loop of explicit 32-byte stores into the same upload heap
  reached 33 to 36 GB/s, the same order as the 44 GB/s of the probe's 4 KiB row (the 235 and the 33 to 36 GB/s are unrecorded observations of scratch versions, not results).
- **st-mem defects: none found that gave a wrong result or blocked a measurement.** Two costs that follow from the design
  as documented, not from a fault in it, are rows 5 and 10. The `DxgiBudgetSource` makes and drops a Direct3D device per
  adapter to learn whether it shares memory; with the delays of the probe that is not seen in the usage figures.

## What this entry does not decide

- **The counts.** Every per-frame figure uses A2 to A8. The two that move verdicts most are the fault census (row 3, 1 to 15
  ms) and maps over tracked pages (row 5, 1 to 6 ms).
- **Other loads.** Map and unmap under 8 threads of faults, take cost while the title's threads run, other CPUs, battery.
- **The GPU side.** How fast shaders read the ring from either heap, tiles from a system-memory heap, behaviour with video
  memory nearly full.
- **Two runs of the same build, one machine, one afternoon.** Run-to-run differences of 25% on memory-bound rows were seen;
  a verdict near a line would need more runs.

## After the redesign

Date: 29 November 2026, the same PC as above. This section answers "What each verdict asks for": the design changes of
that section were made in `st-mem` (one commit each, tests first, listed below), `probe mem` was extended to measure the
new modes, and the probe was run again. Nothing in the numbers above was changed.

| Change | Commit | What it does |
|---|---|---|
| A. guard granularity | `df774d0` | the first write fault on a guarded pool page opens all 16 sub-pages with one protection change and reports all its tracked keys (`GuardGranularity::Page64K`, the default); `Pages4K` keeps the old behaviour per range |
| C. alias map | `8db0f54` | an alias map into a placeholder guards the new view and reports nothing; a map over a view that was there (remap in place, cut view) still reports, because threads of the title may be writing through the range meanwhile |
| B. modes | `5f89973`, `c3e025b`, `2fcde01` | a private region the system can watch starts in guards, is promoted to the write watch after 3 hot takes (at least 1024 pages per GiB written per take) and demoted after 61 quiet takes (256 or fewer per GiB); the thresholds and their arithmetic are in `track_modes.rs` |
| D. budget | `84da840` | `Authority::begin_frame` reads the source once; `admit`, `pressure`, `snapshot` use the reading; the usage compared with the line is the larger of what is registered and what the system reports |
| E, F, G | `46feed1`, `d864754`, `35a35bf` | `note_protect` (the title's own `VirtualProtect`), pinned back-view copies that `free` and `unmap` wait for, `with_private_range`; no verdict row depended on them, the costs of F and G are rows 14 and 15 below |
| probe | `21822af` | `probe mem` measures all of it |

Command, as before, on the tree of `21822af` (the demotion streak was 48 takes in this run and is 61 now: this run's
section 10 is what showed that the constant was off, see "Found while measuring"):

```
cargo run --release -q -p scarturtlett -- probe mem --gb 8 > <bench>\probe-mem-after.md
```

One run, 41 s, `--gb 8`, 20966 MB of physical memory and 20366 MB of commit free at the start, AC power, no
`victory.exe`. No test or build of this repository was running; a shader test run of another checkout had ended minutes
before, and `.gpu-lock` was held for the run. Where a number is compared with the first entry's it is compared with run 1
and run 2 together, and a difference under 25% on a memory-bound row is not claimed. File: `<bench>\probe-mem-after.md`.

### Before and after

Medians. "Before" is run 1 of the first entry unless two numbers are given. The per-frame figures use A2 to A8 above.
Every `fits` in this table, and in "Verdicts after", is conditional on those placeholders and on the streak of 3 hot takes
(`PROMOTE_TAKES = 3`, unmeasured): do not quote it without this line.

| # | Primitive | Before | After | Verdict before | Verdict after |
|---|---|---|---|---|---|
| 1 | `take_dirty`, nothing written | write watch 0.77 ms per GiB, 6.15 ms over 8 GiB | hybrid region (in guards) 7.9 us over 1, 4 and 8 GiB; guards alone 1.8, 4.4, 8.9 us; write watch alone 768 us per GiB (unchanged) | too slow | clean take: **fits** (3.1 GiB, S = 4: 9.5 ms to about 0.03 ms) |
| 1 | `take_dirty` with pages written, 8 GiB | write watch 9.09 ms (1%), 29.17 ms (10%); guards 17.93, 143.2 ms | hybrid 9.13 ms (1%), 29.28 ms (10%) (7 of the 10 rounds ran in the watch: 9.10 and 29.23 ms; the first 3 ran in guards); write watch 9.03, 30.50 ms; guards 16.84, 117.8 ms | too slow | **too slow** with pages written: the walk is gone from quiet regions, the cost of the pages written is not (see below) |
| 3 | guard fault per first write | 1.9 us; 8 threads 3.4 us, 0.9 us wall | 1.9 us; 8 threads 3.0 us, 0.73 us wall (4 KiB opened); 1.9 us, 2.9 us, 1.28 us wall (64 KiB opened) | too slow | per fault unchanged; faults per frame are bounded by the blocks touched: **too slow, borderline** (590 blocks, 1.4 ms) |
| 4 | one 64 KiB copy into a guarded page | 36.9 us (16 faults) against 3.7 open | 36.4 us with 16 faults (4 KiB opened, the old way) and **15.4 us with one fault** (64 KiB opened) against 3.6 open | too slow | 2.4 times faster, still **too slow** (197 fills a frame: 7.3 ms to 3.0 ms) |
| 5 | alias map of a tracked page | 16 keys per page, 512 for 2 MiB; take 20.9 / 365 us; map 1.5 us | **0 keys**; take 9.1 us (an empty take, see row 1); `map` of the alias 2.8 us (1 page), 20.7 us (32 pages) | too slow | **fits** (104 alias maps of one page a frame: 0.29 ms, no upload) |
| 6 | `map` / `unmap`, no tracker | 1.5 / 1.4 us (64 KiB); 2.4 / 1.9 us (2 MiB) | 1.5 / 1.4 us; 2.5 / 1.9 us | fits | fits |
| 9 | authority, its own work | `touch` 88 ns, `admit` 13 ns | `touch` 87 ns, `admit` 23 ns (the lock on the reading, +10 ns) | fits | fits |
| 10 | authority, source on every call | 22.0 to 22.9 us per call; 104 admits 2.3 ms a frame | `begin_frame` 22.7 us once; `admit` on the reading 23 ns; **one frame (`begin_frame`, 104 `admit`, `pressure`, `snapshot`) 26.9 us**; `admit` after `refresh()` 23.2 us (the old cost, kept as a row) | too slow | **fits** (87 times lower per frame) |
| 11 | video memory the driver holds | 12.0 MB | 12.0 MB; the authority now counts it (`usage`, `unregistered`) | unclear | unclear (the figure of a running layer is still unknown) |
| 13 | GPU upload heap | busy 9.96, idle 1.33 GB/s | busy 9.94, idle 1.33 GB/s | unclear | unclear |
| 14 | pinned back-view copy against unpinned | not measured | read 150 to 292 ns (4 KiB), 3.15 to 3.11 us (64 KiB), 59.9 to 58.7 us (1 MiB); write 251 to 427 ns, 3.63 to 3.71 us, 63.7 to 64.1 us | | fits (+0.14 to 0.18 us a call: the pin and two small allocations; nothing at 64 KiB and up) |
| 15 | write into tracked private memory, guarded pages (`with_private_range`) | not measured | 4 KiB 1.90 us, 64 KiB 16.0 us, 1 MiB 231.6 us (a `memcpy` of the same blocks: 0.24, 3.74, 63.7 us) | | fits as a rare call; per page it costs about what a fault does (it opens, records and guards again) |

Rows 2, 7, 8 and 12 did not change in design and their numbers are within the run-to-run spread of the first entry
(clean guard take 1.8 / 4.4 / 8.9 us; back view read 25.4 / 19.4 / 16.3 GB/s; ledger 19.6 / 45.5 / 84.2 ns; upload heap 42 /
40 / 16 GB/s).

### Hypotheses and what the numbers say

| # | Hypothesis | Outcome |
|---|---|---|
| H1 | One fault opening 64 KiB takes a fill from 36.9 us to about 8 us (the estimate of the first entry) | **refuted in size**: 15.4 us. The first-write rows show the same 1.9 us for a fault that opens 4 KiB and one that opens 64 KiB, so the protection call is not where the rest goes; the copy that follows pays 7.4 us more than the estimate, over the other 15 pages (not separately measured; the likeliest cause is the page-table fill after the protection change) |
| H2 | A region the system can watch is cheaper in guards when it is written less than about 340 to 520 pages per GiB per take, and cheaper in the write watch above | consistent with the rows measured at 8 GiB: 1% is 2621 pages per GiB and the watch took 9.03 ms against 16.84 ms for guards; 10% is 26214 per GiB, 30.5 ms against 117.8. Nothing was measured below the line (no row writes 100 to 500 pages per GiB) |
| H3 | A hybrid region is as cheap as the cheaper fixed mode once it has settled | confirmed: 9.10 ms against 9.03 ms (1%), 29.23 ms against 30.50 ms (10%); it never beats the better fixed mode, and its first 3 takes are in guards, which is why its p95 at 10% is 122 ms (one guard take) |
| H4 | The take that promotes costs about one walk (0.77 ms per GiB) more than a take in guards | measured: 493 us against 342 us (+151 us at 1 GiB with 4096 pages written), less than a walk |
| H5 | The take that demotes costs the arming of the open pages (140 ns each, 0.6 ms for 4096) | **refuted**: 11.1 ms. About 10 ms of it is the host query that finds the open pages: `VirtualQuery` walks the page table of the guarded rest of the region, 9.8 ms per GiB (an unrecorded observation of a scratch test of one committed GiB, not kept and not a result: the kept figure is the 11.1 ms of the take). The quiet streak that pays for a switch was corrected from 48 to 61 takes (`2fcde01`) |
| H6 | An alias map costs one protection call (about 0.35 us) more than a plain map | 1.3 us more for one page (2.8 against 1.5 us) and 18 us more for 32 pages (20.7 against 2.5 us): the call guards 512 pages, 36 ns each |

### Per frame, after

A2 to A8 as above; the layer thread and the title's threads are separated because the faults are paid by the latter.

| Row | Assumption | Before | After |
|---|---|---|---|
| 1, private memory, 3.1 GiB | 590 pages (190 per GiB, under the line: stays in guards) | layer 2.4 to 2.5 ms (S = 1), 9.5 ms (S = 4); title 0.26 ms of first writes | layer 0.08 to 0.5 ms (re-arm) + 0.03 ms of clean takes at S = 4 (4 x 7.9 us); title 590 x 1.9 us = 1.1 ms of faults. **Layer fits, title 1.1 ms** |
| 1 | 3545 pages (1143 per GiB, over the promote line: in the watch after 3 takes) | layer 2.4 + 3545 x 0.11 to 0.14 = 2.8 to 2.9 ms; title 1.5 ms | the same: layer 2.8 to 2.9 ms; title 1.5 ms. **Unchanged, too slow** |
| 1 | 5632 pages (1817 per GiB) | layer 3.0 to 3.2 ms; title 2.4 ms | the same. **Unchanged, too slow** |
| 3, pool pages, at most 590 blocks touched | 590 faults a frame at 64 KiB blocks (the reference layer's own count) | 1.2 to 1.6 ms (590 pages) to 11.5 to 15.5 ms (5632 pages) | 590 x (1.9 + 0.51) = **1.4 ms at any of the three counts**, since one fault covers a block (the take after a round of 1024 pages costs 0.52 ms, 0.51 us a block, against 1.15 to 2.3 ms with 16 pages each) |
| 4, 197 fills of 64 KiB a frame | | 197 x 36.9 = 7.3 ms | 197 x 15.4 = 3.0 ms |
| 5, 104 alias maps of one page | A4 | map 0.16 ms + take 1664 keys x 0.7 to 1.3 us = 1.2 to 2.2 ms + 6.5 MiB to copy | map 104 x 2.8 = 0.29 ms, no keys, no copy. At 32 pages each: 2.2 ms (not known to occur) |
| 10, authority | A7: 104 `admit`, 1 `pressure`, 1 `snapshot` | 2.35 ms | 0.027 ms |

The upload side of the whole-page report is not in the table: a page reported for one store means up to 64 KiB to copy
for 4 KiB changed. The reference layer's own figures (22 MB found written in 590 blocks, 9.5 of 16 pages a block) put the
extra at about 15 MB a frame, 1.5 ms of copy at 10 GB/s on the GPU side, against 10 ms of faults saved on the title's
threads at the high assumption. That is arithmetic from the first entry's assumptions, not a measurement of uploads
(there is no upload yet); `GuardGranularity::Pages4K` is there for the ranges where it does not pay.

### Verdicts after

- **Too slow, still**: row 1 with pages written at the middle and high assumptions (the cost is per page written, 0.57 to
  2.8 us, and the walk was not the main part there), row 3 as a borderline 1.4 ms (the count of blocks touched a frame is
  the number that decides, from the census), row 4 (3.0 ms for 197 fills).
- **Now fits**: row 1 for clean regions, row 5, row 10.
- **Unclear**: rows 11 and 13 (nothing in this change touched them).
- **Not reverted**: every change shows a gain on the number it was made for (B: quiet regions; at the busy assumptions the hybrid only matches the write watch, it does not beat it). The two that gained less than expected (the
  fill, H1; the cost of leaving the watch, H5) are kept, with the numbers above.

### Found while measuring

- **A stress run found real losses in the first version of the modes.** A page that a fault was opening in step with a
  take could stay open with its mark set; while the system watched the region nothing put it back, and the demotion
  trusted the marks. 7 runs in 100 of the multi-thread test lost 1 or 2 pages. The demotion now goes by what the host says
  (that is the host query of H5), and the same test passes 300 runs in 300, the whole tracker suite passes 100 runs in 100,
  and a deterministic test with a hook between the two steps of a demotion fails when the steps are swapped.
- **Leaves that a process has used are scanned by every later take.** The hybrid clean take is 7.9 us at 1, 4 and 8 GiB
  because the 4 KiB-guard cases before it left 8 leaves of the tracker's table allocated (the table is reused, never
  freed, so that the fault handler can read it without a lock) and a take scans every leaf it holds. It is the 8.9 us of
  the 8 GiB guard row: 1.1 us per GiB of address space ever tracked, whatever the region tracks now. A process that tracks
  100 GiB once pays 110 us a take for good; not fixed here.
- **The first take after registration looked hot.** It reports everything written since the reservation (kept, as the
  system's own watch always did) and counted toward a promotion: found in section 10, where a promotion came a take early
  (`c3e025b`).
- **The unpinned back-view write does land after `free`.** The race, run for 2,000 rounds with 64 KiB copies, put 13.7
  million bytes on pages after `free` had returned (an ignored test keeps the demonstration); the pinned call put none.

### What this does not decide

- **The counts** are still the assumptions A2 to A8. A census of faults per 64 KiB block per frame, of maps over tracked
  pages, and of pages written per take per GiB would replace them. The promotion thresholds were worked out from costs;
  only the streak of 3 hot takes has no measurement behind it.
- **Uploads.** Reporting whole pages trades faults for bytes to copy; nothing here measures an upload.
- **One run** of the new probe on one machine; the rows that did not change agree with the first entry within its spread.
