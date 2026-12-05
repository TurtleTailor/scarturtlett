# Stream ring against per-draw copies on the reference PC (`probe stream`)

Date: 29 November 2026 (the runs and the commits of this entry are of that day; the file name carries 2026-11-30, the date of the plan that asked for it, and is kept because other documents and code comments cite it). Machine as in `docs/perf/baseline.md`: i5-13450HX (16 logical processors), 32 GB of RAM (20.8 GB
free at the start), RTX 3050 6GB Laptop, Windows 11 build 26200, on AC power, power plan Balanced. The GPU was idle at P5,
525 MHz, 15 W, 62 C, with 557 MB in use by the desktop, before the first run. No process named `victory.exe` was running.
Tool: `scarturtlett probe stream`, release build of the tree that is commit `e4fd217`. No game was involved. `MB` is a
mebibyte and `GB/s` is 2^30 bytes per second, as in `docs/perf/method.md`.

This entry measures the "stream" path of spec section 5.6 on its own: constants and other small CPU-written data copied at
submission time into a per-frame ring in a GPU upload heap and read by shaders as raw root views at 16-byte aligned
addresses, against today's way of copying every constant block to a 256-byte slot with a copy command and two barriers
before each draw. Both are modelled with trivial compute dispatches; the entry says what that leaves out.

**Verdict: supported by this probe.** At 4,500 draws a frame the ring removed 11.7 ms from the modelled frame (12.5 and
12.6 ms of CPU record plus execute-and-wait down to 0.88 and 0.85 ms, in the two runs), of which 4.3 to 4.5 ms is CPU
recording and 7.0 to 7.2 ms is GPU time; a raw root SRV at an address that is 16-byte aligned and not 256-byte aligned read the right data in all
4,500 of 4,500 blocks in both runs, and the debug layer had nothing to say about it. What this does not show is in
"What this entry does not decide".

## Hypotheses

| # | Hypothesis (before the run) | From | Outcome |
|---|---|---|---|
| 1 | A raw root SRV accepts a 16-byte aligned address that is not 256-byte aligned and reads the right data | spec 5.6 ("constants are read as raw root views, so the console's 16-byte alignment needs no fix-up copy") | confirmed: 0 mismatches in 4500 blocks, both runs; debug layer: 0 errors, 0 warnings |
| 2 | A root CBV at such an address is rejected or undefined | the 256-byte placement rule of constant buffer views | the debug layer rejects it (one error per call); the GPU read the right data all the same (0 mismatches in 256 blocks, with and without the layer) |
| 3 | Removing the per-draw copy and its two barriers removes most of the per-draw cost | spec 5.6 ("what it is meant to remove per frame"); the local research notes' figure of about 35k barriers a frame on this GPU class (outside the repository) | confirmed: record 5.0 / 4.8 ms to 0.54 / 0.53 ms, execute and wait 7.5 / 7.8 ms to 0.33 / 0.32 ms, GPU 7.2 / 7.5 ms to 0.22 ms (run 1 / run 2) |
| 4 | Putting the ring in a GPU upload heap instead of an ordinary one changes the frame | the design's choice of a GPU upload heap | not seen: record, execute and wait and GPU times are the same within 0.07 ms; the CPU write rate is lower (8.1 against 11.7 GB/s) and does not show in the record time |
| 5 | The first frame after the GPU has been idle is slower, and CPU writes into the GPU upload heap run several times slower | the memory probe (`docs/perf/log/2026-11-30-memory-primitives.md`, row 13) | seen in run 1 (2.3 against 8.1 GB/s, first frame 4.2 ms of execute and wait, p95 6.4 ms) and, for the write rate only, in the discarded run (1.16 GB/s); not seen in run 2 or with a 20 s wait |

## Command and runs

```
cargo run --release -p scarturtlett --offline -- probe stream > <bench>\probe-stream.md
```

Defaults: 4500 draws of 256 bytes, 200 frames in each mode, an idle wait of 6000 ms. Files in the measurement root
`<bench>`: `probe-stream.md` (run 1), `probe-stream-run2.md` (run 2, started 18 s after run 1 ended), and
`probe-stream-idle20.md` (`--idle-ms 20000`, one more run to look at the idle effect; not one of the two runs). Each run
takes about 13 s (26 s with the long wait). The runs were made while the GPU lock of the shared measurement folder was
held, with no `victory.exe`, and with an idle-priority sampler of the Windows GPU engine counters beside them (every
process above 1%; one reading takes about 2 s, so a run has 5 to 12 readings: coarse, enough to see a heavy user).

What the sampler saw besides the probe, in run 1, run 2 and the 20 s run: the `System` process (pid 4) used a copy engine
at 16 to 35% in 22 of 24 readings, also before the probe started, so the GPU was not completely idle by the system's own
counters; two test binaries of other checkouts (`victory_shader`) used the 3D engine at 1 to 2%. The probe's own process
showed once in each run, at 56 to 62%. Other agents' cargo test runs were on the CPU during these minutes.

**A first run was discarded.** It was made before the sampler existed, at 11:34, and took 63 s instead of 13. Mode B's
execute-and-wait median was 42.0 ms with 0.24 ms of GPU time between its two timestamps, and A's GPU median was 24.3 ms
(min 7.5) against 7.2 and 7.5 ms (min 6.7 and 6.8) in the runs below. The cause was not found; the pattern, GPU work that
takes 0.24 ms between its timestamps and 42 ms to be reported complete, is what another GPU client would produce, and the
sampler was added so that the next such run is named. The run was repeated at once with the sampler and the result was as
in the two runs below. No number of the discarded run is used in the tables; its idle write rate (1.16 GB/s, a CPU-side
figure of the same kind as run 1's) is quoted only in hypothesis 5, as a second sighting of the slow state.

How a statistic is read: for each mode, 200 frames, each recorded, executed and waited for before the next; `min / median /
p95` over the 200, and the first frame apart. Times are milliseconds. The debug layer is off for every timed frame and is
enabled only after they are done, for step 1 (a second device); a test (`the_timed_steps_raise_no_debug_layer_error`, run
alone) runs the same timed steps on a debug-layer device and finds 0 errors and 0 warnings, so the commands are valid.

## Step 1: raw root views at 16-byte alignment

| | Run 1 | Run 2 |
|---|---|---|
| Constant buffer | GPU upload heap | GPU upload heap |
| Blocks (256 bytes each, first at offset 16, one every 256) | 4500, all at an address that is not a multiple of 256 | same |
| Root SRV, checksums that differ from the CPU reference | 0 | 0 |
| Root SRV, debug layer messages | errors 0, warnings 0 | errors 0, warnings 0 |
| Root CBV at the same addresses (first 256 blocks), no layer | every checksum matched | every checksum matched |
| Root CBV, debug layer messages | errors 256 | errors 256 |

The checksum is 32-bit FNV-1a over 32-bit words, computed by the shader and by the CPU from the same two constants; each
block has its own pattern made at run time, and the bytes between blocks are filler, so a block read from a rounded-down
or shifted address cannot match. One dispatch per block, with the root view set to the block's own address. The text of
every one of the 256 debug-layer errors for the root CBV is the same: the pointer is incorrectly aligned and the device
requires a multiple of 256. So the layer treats a root CBV at such an address as a mistake, while this GPU and driver read
it correctly; that is not a promise the design may use (other GPUs, other drivers, the layer in a debug build), and a raw
root SRV, which the layer accepts, is the right form.

## Step 2 and step 3: frame times

Mode A is today's approach, modelled: per draw, a block written into a staging upload buffer, a copy command into a
256-byte slot of a default-heap buffer between two transition barriers, a root CBV at the slot, one `Dispatch(1, 1, 1)`.
Mode B is the ring in a GPU upload heap: per draw, a block written at the next 16-byte aligned offset of the mapped ring
(its first block at offset 16, so no block sits on a 256-byte boundary), a root SRV at that address, one dispatch. Mode B2
is the same with the ring in an ordinary upload heap. B and B2 are run with the GPU warm (300 ms of copy work just before),
and B again after an idle wait of 6000 ms. Order: A, B warm, B2, B after idle.

**Record (CPU), ms: min / median / p95 (first frame)**

| Mode | Run 1 | Run 2 |
|---|---|---|
| A | 4.267 / 5.013 / 10.122 (7.731) | 4.284 / 4.807 / 6.640 (6.640) |
| B, GPU warm | 0.472 / 0.543 / 0.832 (0.966) | 0.475 / 0.526 / 0.618 (0.575) |
| B, after 6000 ms idle | 0.479 / 0.544 / 0.629 (0.987) | 0.473 / 0.535 / 0.728 (0.888) |
| B2, GPU warm | 0.475 / 0.605 / 0.971 (0.579) | 0.461 / 0.529 / 0.640 (0.967) |

**Execute + wait (CPU), ms**

| Mode | Run 1 | Run 2 |
|---|---|---|
| A | 6.803 / 7.518 / 9.037 (9.456) | 6.944 / 7.784 / 8.565 (8.167) |
| B, GPU warm | 0.284 / 0.332 / 0.771 (0.478) | 0.284 / 0.322 / 0.919 (0.445) |
| B, after 6000 ms idle | 0.310 / 0.371 / **6.350** (**4.214**) | 0.314 / 0.351 / 0.633 (0.566) |
| B2, GPU warm | 0.291 / 0.339 / 0.557 (0.510) | 0.282 / 0.327 / 0.806 (0.444) |

**GPU time between the first and the last timestamp of the frame, ms**

| Mode | Run 1 | Run 2 |
|---|---|---|
| A | 6.678 / 7.240 / 8.175 (7.435) | 6.785 / 7.452 / 8.274 (7.208) |
| B, GPU warm | 0.215 / 0.216 / 0.219 (0.216) | 0.215 / 0.216 / 0.220 (0.217) |
| B, after 6000 ms idle | 0.243 / 0.244 / **5.213** (**3.554**) | 0.242 / 0.243 / 0.246 (0.244) |
| B2, GPU warm | 0.215 / 0.217 / 0.220 (0.217) | 0.216 / 0.217 / 0.221 (0.217) |

Timestamp queries were available on the queue, so none of the GPU figures is missing or estimated.

**What a frame holds, counted while it was recorded** (the one timestamp resolve of every frame is not counted)

| Per frame | A | B (all three) |
|---|---|---|
| Dispatches | 4500 | 4500 |
| Copy commands | 4500 | 0 |
| Barriers | 9000 | 0 |
| Bytes written by the CPU | 1,152,000 | 1,152,000 |

**CPU write rate into the buffer, GB/s: median / slowest 5% / first pass.** One frame's blocks written one after another
with nothing else between them (the staging buffer in A, the ring in B and B2); one pass that is not timed, then 200.

| Target | Run 1 | Run 2 |
|---|---|---|
| A: staging, ordinary upload heap | 22.21 / 11.25 / 14.44 | 24.11 / 22.31 / 17.68 |
| B: ring, GPU upload heap, warm | 8.10 / 5.05 / 5.01 | 8.09 / 5.05 / 5.04 |
| B: ring, GPU upload heap, after 6000 ms idle | **2.32** / 2.21 / 2.34 | 8.09 / 5.07 / 5.05 |
| B2: ring, ordinary upload heap | 11.64 / 10.87 / 6.84 | 11.87 / 10.75 / 11.78 |

## Arithmetic: what the ring saves a frame at 4,500 draws

Medians, in milliseconds per frame of 4500 draws (the frame in the probe is recorded, then executed and waited for, so its
two CPU parts add):

| | Run 1: A | Run 1: B | A minus B | Run 2: A | Run 2: B | A minus B |
|---|---|---|---|---|---|---|
| Record (CPU) | 5.013 | 0.543 | 4.470 | 4.807 | 0.526 | 4.281 |
| Execute + wait (CPU) | 7.518 | 0.332 | 7.186 | 7.784 | 0.322 | 7.462 |
| Sum of the two | 12.531 | 0.875 | **11.656** | 12.591 | 0.848 | **11.743** |
| Ratio of the sums | | | 14.3 | | | 14.9 |
| GPU time | 7.240 | 0.216 | 7.024 | 7.452 | 0.216 | 7.236 |

12.531 - 0.875 = 11.656 and 12.591 - 0.848 = 11.743; per draw that is 2.59 and 2.61 microseconds, of which 0.99 and 0.95
microseconds are recording (4.470 / 4500 and 4.281 / 4500) and 1.56 and 1.61 are GPU time (7.024 / 4500 and 7.236 / 4500).
The execute-and-wait part contains the GPU time, so the 7.2 ms and the 7.0 ms are the same milliseconds seen from the CPU
and from the GPU: the sum to count for a frame that records and then waits is 11.7 ms; for an engine that overlaps the CPU
of one frame with the GPU of the previous, the saving is 4.3 to 4.5 ms of CPU and 7.0 to 7.2 ms of GPU, each on its own
side. 11.7 ms is 35% of the 33.3 ms of a frame at the 30 frames a second target of spec section 2. It was not scaled
to the local research notes' figure of about 35k barriers a frame (3.9 times the 9000 here) because the cost of a barrier depends on what is around
it, which this probe does not have.

A against B, same rule as `docs/perf/method.md` (the [min, max] of the two runs' medians on each side): record A
[4.807, 5.013] against B [0.526, 0.543]; execute and wait A [7.518, 7.784] against B [0.322, 0.332]; GPU A [7.240, 7.452]
against B [0.216, 0.216]. No range overlaps, so every measure is better with the ring. Run-to-run spread of the medians
is 4.2% (A, record), 3.5% (A, execute and wait) and 3.2% (B, record).

## What the numbers say about each question

- **Is a 16-byte aligned raw root view enough?** Yes on this GPU and driver and under the debug layer: 4,500 blocks in
  each of two runs, 0 mismatches, 0 messages. The same shader through a root CBV is flagged by the layer and works on this
  hardware; only the root SRV form is safe to design on.
- **Does it remove the copy and barrier cost?** Yes: 4500 copies and 9000 barriers a frame become 0 and 0, and the CPU
  recording drops about 9 times, the execute and wait about 23 times, the GPU time about 34 times. B's remaining record
  time (0.53 ms) is 0.12 microseconds a draw, of which the CPU writes into the ring are 0.09 to 0.13 ms (1.15 MB at 8 to
  12 GB/s).
- **GPU upload heap or ordinary upload heap for the ring?** No difference in the frame: B and B2 record, wait and GPU
  times agree within 0.07 ms. The GPU reads 1.15 MB a frame from system memory in B2 without a visible cost here. The
  difference that does show is the CPU write rate (8.1 against 11.7 GB/s) and the dependence on the GPU's state below.
- **GPU power state.** The first frame after an idle wait, and the few after it, were slow in run 1 only: GPU time 3.55 ms
  for the first frame, and the slowest ten of 200 frames at or above 5.2 ms (p95), against 0.24 ms; the CPU write rate into
  the ring 2.3 GB/s against 8.1. In run 2 the GPU time and the write rate were normal after the idle wait. In the run with
  a 20 s wait they were normal too (0.24 ms, 8.1 GB/s), though its first frame took 2.5 ms of execute and wait against a
  0.36 ms median, so that frame was slower on the CPU side of the wait. The worst case of a first frame after a pause is
  therefore real and can cost about 4 ms on that frame and about 70% of the write rate; it did not repeat on
  demand, and the run that shows it is one of three. A real frame keeps the GPU busy, so the warm figures are the
  relevant ones; the idle figures are the worst case, the first frame after a pause.

## Found while measuring

- **The debug layer says a buffer's initial state is ignored.** The first version of the probe created its default-heap
  buffers in the unordered-access and constant-buffer states and the GPU upload heap buffer in the generic read state; the
  layer warned (`Ignoring InitialState ... Buffers are effectively created in state COMMON`) and the barriers that named
  those states as their "before" state did not describe the buffers. The probe now creates every default-heap and GPU
  upload buffer in the common state and moves each to the state it needs with an explicit barrier before the timed frames.
  The timed steps then raise 0 errors and 0 warnings on a debug device.
- **A ring start of 16 against 64 bytes: an unrecorded observation, not a result.** A scratch run, not kept and with no file on record, with the ring's first block at offset 64 instead of
  16 gave, for B2, 24.6 GB/s of CPU write rate against 11.6 and 11.9 here, and for B 8.6 against 8.1: blocks of 256 bytes
  that start on a 16-byte boundary but not on a 64-byte one write partial cache lines into write-combined memory, which
  halves the rate into an ordinary upload heap (the cause is the likely one, not isolated); the GPU upload heap is limited
  by the link and barely moved. Frame record times moved by 0.03 ms or less (0.51 and 0.50 ms against 0.53 and 0.53),
  inside the run-to-run spread. The probe leaves the start at 16 because that is the console's alignment and the point of
  the check; a 64-byte start is a possible refinement of the ring and is not measured as one. Because no run of it is on file, the figures above are not to be quoted as a measurement, and the claim that a 64-byte start doubles the CPU write rate must not reach the specification or `docs/memory-model.md` as a fact: it is a hypothesis for the mode asked for in "What this entry asks for".
- **The root CBV test runs after every timed step.** An address that a GPU does not accept may remove the device. It did
  not here (0 mismatches), but the probe is built so that a removal during that test is recorded as the test's outcome and
  the debug-layer part then uses a new device.

## What this entry does not decide

- **Real draws and real shaders.** Every draw is a trivial dispatch of 64 threads that read one block. GPU time per draw
  of A (1.6 microseconds) is what the barriers and copies cost around trivial work; the probe did not split it into barrier,
  copy and dispatch parts, and with real draws the GPU may hide some of it behind its own work, or lose more. The title's own draws, pipeline creation and texture budget are untouched.
- **`ExecuteIndirect`.** Nothing here reads draw arguments from the ring, which is the other use the spec names.
- **A busy GPU and several frames in flight.** The CPU waits for the fence of every frame, so the GPU idles while the CPU
  records and the ring is never rewritten while the GPU reads it. The wrap of the ring across frames in flight (a ring of
  several frames, the fence that guards each) is tested in the allocator as a type, not on the GPU.
- **The game.** Every block is a generated pattern; no title memory, title data or title constant is involved.
- **Other GPUs and drivers.** One adapter, one driver, one afternoon, one PC; the root CBV result in particular is not a
  promise.
- **The idle effect's cause.** Run 1 shows the slow state and two other runs do not; the sampler saw a copy engine used by
  the system in nearly all readings of all of them. Whether that, what ran before the wait, or something else decides it
  is not known. A verdict that depends on that frame needs more runs and more idle waits.

## What this entry asks for

- A measurement with real draws: the same two modes inside the replay of a recorded frame (M4), with the title's own
  constant counts and sizes, so that 4500 draws of 256 bytes becomes a measured distribution.
- A busy-GPU variant of this probe (a second queue or device keeping the GPU working) to see whether the ring's saving
  survives when the GPU is not waiting for the CPU, and to settle the placement question under load.
- Several idle waits (2, 6, 20, 60 s) with several repeats each, to find when the slow first frame appears.
- If write throughput into the ring becomes a bottleneck: a ring whose blocks of 64 bytes or more start on a 64-byte
  boundary, measured as its own mode.
