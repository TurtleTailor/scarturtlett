# Slim_Shady core: first memory changes (2026-12-01)

Machine: i5-13450HX, RTX 3050 Laptop 6 GB (DXGI budget about 5.2 GB), 32 GB RAM,
Windows 11. Layer: `imported/slim-shady` built in release. Route: `cell`, 100 s
in the scene, measured with `scarturtlett bench` and read with `report`. One
game process at a time. Each line below is one run unless it says otherwise;
"warm" is the tool's own flag (no pipelines being made).

Every run used the switches the fork's launcher applies on a card over 4.5 GB
with frame generation off (levels held from the first viewed, textures in PC
memory, relay 2, 6 pipeline workers), plus what the row says.

## Hypotheses

1. A 256 KiB window grid with tails lowers RAM and VRAM without slower frames
   (reported by the Victoire-NVIDIA fork on a larger card).
2. Texture levels on demand, required on the NVIDIA fork for this card, also
   helps here.
3. Render targets placed on the title's physical pages lower the card's use
   with the picture unchanged, once a discard follows the aliasing barrier.
4. Title memory in the page pool can be given to the card in place (no host
   copy), removing most of the 3.1 GB of host copies.

## Results

| Run | Frame ms, median | Private MB, peak | Process VRAM MB, median | Warm | Note |
|---|---|---|---|---|---|
| base-2 | 101.2 | 21347 | 5612 | yes | launcher switches only |
| win256-1 | 74.8 | 20010 | 5320 | yes | builds running beside it: time is soft |
| mem1-1 (256 KiB windows) | 85.2 | 20126 | 5363 | yes | |
| ref-1 (256 KiB windows, after a reboot) | 91.5 | 19951 | 5255 | no | card 5324 of 5233 MB |
| lod1-1 (levels on demand) | 222.8 | 25212 | 5474 | yes | |
| alias1-1 (windows + targets on pages) | 93.6 | 19599 | 5147 | no | card 5224 of 5233 MB |
| alias1-2 (same) | 97.2 | 20306 | 5430 | yes | |
| norelay-1 (alias + relay off) | 188.4 | 18140 | 5101 | no | |
| view1-1 (alias + relay off + pool memory in place) | 307.8 | 18474 | 5042 | no | host copies 3150 to 2985 MB |

The layer's own counters with targets on pages: 253 to 255 targets on shared
tiles, 314 MB held against 545 MB as committed textures (231 to 238 MB saved),
committed render-target, depth and unordered-access textures 1180 MB to 642 MB,
no stale reads. Screenshots at 50 s and 90 s show no block artifacts.

Pool memory in place: 12,396 windows asked, 1,147 placed, 158 MB in place;
turned down 6,626 while the runtime changed a mapping, 2,352 not contiguous in
the section, 2,271 with pages not mapped, 892 not view memory.

A probe made for hypothesis 4 found that a pagefile section opened as a host
heap from its file mapping keeps its commit charge after the heap, the handles
and the process are gone (about 16 GB over five probe runs on driver 610.88,
cleared only by a reboot). The code refuses that call; the route used opens a
view by address, which did not leak.

## Verdicts

1. Confirmed for memory: about 1.3 GB less private memory and about 250 to
   290 MB less VRAM. Frames are not slower (85 to 92 ms against 101 ms); the
   size of the gain in time is not established. Now the default of `play`.
2. Refuted on this core: more than twice the frame time and 4 GB more RAM.
3. Confirmed inside the layer (231 to 238 MB of targets, picture unchanged in
   the screenshots taken). The process's VRAM median does not fall by that
   amount in every run (5147 cold, 5430 warm): the card stays near its budget
   because textures take the room. Now the default of `play`.
4. Refuted as built: it needs the relay off, which doubles the frame time, and
   places 158 MB. Left in the tree behind `VICTORY_INPLACE_VIEW`, off.

Dropped draws per frame ranged from 322 to 1170 between identical runs and were
not used to judge any change.

## Second round (same day): card reserve, small when full, texture-block gate, window mirror

Same machine, route and launcher switches; `play` now starts with 256 KiB
windows and targets on physical pages. One run each.

| Run | Frame ms, median | Private MB, peak | Process VRAM MB, median | Samples above budget | Note |
|---|---|---|---|---|---|
| vramoff-1 (gate, reserve and small-when-full off) | 82.1 | 20238 | 5193 | 95% | |
| gateonly-1 (texture-block gate on) | – | – | – | – | the title ends during loading; so did two runs with all three on |
| smallonly-1 (small when full only) | 87.2 | 19886 | 4998 | 63% | |
| vram2-1 (512 MB reserve + small when full) | 79.3 | 20421 | 5359 | 100% | |
| mirror1-1 (vram2 + window mirror) | 87.6 | 19560 | 5317 | 100% | host copies 3168 to 770 MB; mirror heaps 2720 MB |

Window mirror, from the layer's line: 170 heaps of 16 MiB (2720 MB) hold 1733 MB
of mapped title pages, 662 MB of them shared by more than one window; 643 MB of
separate copies avoided. Host copies plus mirror heaps come to 3490 MB against
3168 MB of host copies without it.

Verdicts:
- Texture-block gate as ported: refuted (it ends the title). Off in `play`.
- Small when full: one run shows 195 MB less VRAM and fewer samples above the
  budget; not confirmed, because the next run with it on (vram2-1) is at 5359 MB.
  The process VRAM median moves by 150 to 350 MB between runs of the same
  build, so single runs cannot rank these switches.
- The 512 MB reserve: no effect shown by one run.
- Window mirror as built: refuted for memory (about 320 MB more held), because
  a third of its heap space is unused; with full heaps it would hold about
  665 MB less than separate copies. Off.

## Third round (same day): the window mirror with compacted heaps and the view fix

Cause of the unused heap space: a page never moved and a heap went back only
when all of it was free. Now new pages take the fullest heap, and pages of the
sparsest heaps are moved while the host is at rest.

A repeat of the first good run removed the device (1 of 3 runs with the mirror,
none of about 15 without). A diagnostics build with the debug layer named it: a
shader resource view over a 4 GiB reserved buffer that ends in the buffer's last
8 elements is refused by this driver and the device goes. Windows that reach a
region's last tile now stay copies and every view must lie inside its window.

| Run | Frame ms, median | Private MB, peak | Free RAM MB, min | Process VRAM MB, median | Note |
|---|---|---|---|---|---|
| vram2-1, vram2-2 (no mirror) | 79.3, 81.4 | 20421, 20169 | 562, 569 | 5359, 5168 | |
| mirror2-1 (compaction, before the view fix) | 75.7 | 19408 | 972 | 5081 | heaps 1776 MB, 0.7% unused |
| mirror2-2 | – | – | – | – | device removed during loading |
| mirror3-1 (with the view fix) | 73.5 | 19329 | 941 | 5076 | heaps 1824 MB, 1.9% unused |
| mirror3-2 | 84.8 | 19445 | 1009 | 5095 | heaps 1760 MB, 1.1% unused; 2 windows kept as copies at a region's end |
| mirror3-3 to 3-5 (25 s in the scene) | – | – | – | – | no device removal, no invalid view |

Host copies of title memory 3168 MB become 770 MB of copies plus 1760 to 1824 MB
of mirror heaps: about 600 MB less. Verdict: confirmed (three full runs agree
on the peak, about 0.8 to 1.0 GB lower; five runs in a row without a removal).
Now the default of `play`.

Also seen with the debug layer, with and without the mirror: about 13,000
messages per run of a root shader resource view set on a buffer still in the
copy-destination state, and about 700 of a descriptor table whose range type
does not match. They come with the imported core and are not fixed here.

## Fourth round (same day): what else holds RAM; lean card copies; allocator trim

A reading of the code and one diagnostics run named the candidates. The layer's
own allocations are 1253 MB (its blocks of 32 MB and more: 252 and 82 MB), so
the two private regions of 740 to 935 MB seen in every run are not the layer's.
About 1,500 host command lists are alive (some 1,090 held by title lists or in
flight, 180 in the idle pool, 230 back lists of the thin translation).

| Run | Frame ms, median | Private MB, peak | Private MB at the end | Note |
|---|---|---|---|---|
| mirror3-1, mirror3-2, cur-1 (defaults) | 73.5, 84.8, 80.1 | 19329, 19445, 19367 | 17950, –, 18052 | upload buffers about 890 MB, host copies 770 MB |
| snap0-1 (no snapshot pool) | 78.2 | 19355 | 17954 | the big private regions are still there |
| sendbar-1 (send spare capped at 256 MB) | 85.0 | 19384 | 17873 | upload buffers 602 MB; a build ran beside it |
| lean1-1 (lean card copies) | 76.5 | 18889 | 17533 | host copies 304 MB, 500 MB not made; a build ran beside it |
| trim1-1 (lean copies + allocator trim, 30 s) | 74.7 | 19102 | 17677 | 2802 list allocators taken anew, 103 lists let go, 126 MB of spare chunks trimmed; 1481 lists still alive |

Verdicts:
- Snapshot pool as the owner of the big regions: refuted.
- Send spare cap: 290 MB less in upload buffers, no change in the process's
  peak; not adopted (its cost in frame time is not measured).
- Lean card copies: confirmed by the layer's counters in two runs (about 470 to
  500 MB of host copies not made, no side that could not be made, picture
  unchanged in the screenshots); the process's peak is 0.25 to 0.5 GB lower,
  which is near the spread between runs. Now the default of `play`.
- Allocator trim: no gain shown. The allocators are taken anew as designed,
  but the process's memory with it (19102 MB peak) is not below lean copies
  alone (18889 MB). Most lists are held by the title's own lists, which the
  trim cannot let go. Left off.

## Fifth round (same day): frame time; who commits the process's memory

Frame time, quiet machine, defaults of the fourth round plus what the row says:

| Run | Frame ms, median | GPU ms a frame at the end of the route |
|---|---|---|
| fref-1, cur-1, t2ref-1 (defaults) | 85.4, 80.1, 79.8 | 55 to 61 |
| awake0-1, awake0-2 (`VICTORY_CARD_AWAKE=0`) | 72.8, 75.0 | 39 to 48 |
| indw0-1 (`VICTORY_INDIRECT_WINDOW=0`) | 79.0 | 55 to 57 |
| cardkb-1 (`VICTORY_CARD_BUFFERS_MIN_KB=1024`) | 102.9 | 62 to 65 |

Verdicts: the card-awake job off is confirmed (two runs each way; about 12 ms
less on the GPU) and is now the default of `play`. The indirect window off
changes nothing. The bigger card-buffer threshold is slower.

Memory: an allocation trace of one run (system tracing with stacks, each commit
attributed to the first module above the system's allocator) gives, in the
scene: 11.4 GB committed in the process by the system's video memory manager
for the Direct3D runtime and the driver, 9.1 GB by the layer and the title,
2.6 GB by the driver's own heaps. The first figure matches the card's own
memory in use plus the PC's memory shared with the card, so GPU memory of
either kind is charged to the process: what the layer saves there is saved in
the process's commit. The save template was rebuilt from its original source
before t2ref-1; that run matches the earlier references.

## Sixth round (2026-12-01 and 02): waits that wait for nothing, lazy compare

Hypotheses: (5) leaving out full waits when nothing wrote since the last one
(`VICTORY_QUIET_WAITS`, with `VICTORY_UAV_FOLD` and `VICTORY_WAIT_SHARE`)
shortens the frame, as measured by the fork they come from on larger cards;
(6) comparing only the hot, forced and swept pieces of big card copies
(`VICTORY_LAZY_COMPARE_MB=64`, `VICTORY_LAZY_NARROW=1`) shortens the frame.

Barrier counts per frame, now printed in release builds
(`VICTORY_BARRIER_STATS=1`): about 2,400 `ResourceBarrier` calls, 2,165
transitions, 1,051 waits on every resource, 76 aliasing barriers; 807 full
waits asked by the title's calls and 208 by the argument clamps.

| Run | Frame ms, median | Note |
|---|---|---|
| bstat-1, -2, -3, -4 (counters only) | 73.2, 82.8, 80.8, 83.1 | -2: a 4K video played beside it; -3, -4: a compiler ran beside it in 4 and 9 of 21 samples |
| quiet-1, -2, -3 (quiet waits) | 88.5, 83.5, 72.4 | -2: the video; 713 waits on every resource instead of 1,051 |
| waits3-1 (all three rules) | 82.0 | fold and share would remove 3 and 1 waits a frame |
| lazyq-1, -2 (lazy compare) | 72.5, 72.4 | the compares read 130 MB a frame instead of 349 MB; 2 pieces a frame found late (0.13 to 0.15 MB), longest 281 to 300 ms uncompared |

Verdicts:
- (5) not shown: the runs with and without the rule cover the same range
  (72 to 88 ms). A third of the waits on every resource go, the frame does not
  get shorter on this card. Left off.
- (6) not shown: 72.4 and 72.5 ms are equal to the clean references (72.8 to
  75.0 ms with the card-awake job off). The card reads 62% less in compares
  and the GPU time per frame does not change. Left off, since pieces found late
  are a risk with no gain to pay for it.
- The median frame time of identical runs spreads over about 10 ms, more when
  another program uses the card or the processor: this method only shows gains
  above that.

A finding of these runs: with a 4K video playing, the system lowered the
process's video-memory budget to 4,842 MB and the layer stayed at 5,335 MB; the
GPU time per frame rose from 42-47 ms to 56-71 ms. The layer does not follow a
falling budget.

## Seventh round (2026-12-02): frame generation; the texture-block gate redone

Frame generation. DLSS frame generation is refused by the vendor's library on
this card. FSR 3 frame generation over DLSS upscaling was ported from the
NVIDIA fork (`--framegen 2 --fg-type fsr`, AMD's two signed libraries named by
`VICTORY_FIDELITYFX_DIR`; they are not in the repository).

| Run | Real frame ms, median | Private MB, peak | Process VRAM MB, median | Note |
|---|---|---|---|---|
| defaults without frame generation (earlier rounds) | 72.4 to 75.0 clean | 18900 to 19500 | 5140 to 5350 | |
| fsr2-1, fsr2-2 (FSR 3 at 2x) | 72.6, 78.2 | 18712, 18853 | 4741, 4806 | 110 presents with it on per ten lines, none off, no prepare failure |

The layer's line: the swap chain holds 31 MB of the card and 29 MB of shared
memory, the context 91 MB, copies of its inputs 28 MB (the depth and motion
vectors stand on physical pages and are copied at the upscaling: 110 frames
copied, none not made). The on-screen counter shows twice the real rate
(12.4 real, 24.8 shown; 9.7 and 19.4). Two screenshots show no ghosting or
doubled interface. Verdict: confirmed that it runs at no cost in real frame
time; the process's video memory is lower with it because `play` then keeps
80% of the room for textures instead of 86%. How even the shown frames are
paced was not measured.

Texture-block gate. The first port ended the title because the layer waited
for a lock it already held at the first refusal. Redone from the original
commit, with a response to a falling budget (`VICTORY_FOLLOW_BUDGET`).
gate2-1 (gate and budget following on): completes, 77.2 ms, 19286 MB; the card
was 209 MB over its budget for 88.6 of about 100 s although 1,266 MB of idle
copies were let go. Verdict: it no longer ends the title; it does not yet keep
the card under its budget. Left off.

## Eighth round (2026-12-02): frame generation by default; the gate with it

`play` now asks for frame generation at 2x when no option says otherwise
(`--no-framegen-ready` starts without). AMD's libraries are looked up in a
`fidelityfx` folder beside the program.

| Run | Real frame ms, median | Private MB, peak | Process VRAM MB, median | Note |
|---|---|---|---|---|
| fgdef-1, fgdef-2 (no option: FSR 3 at 2x) | 74.8, 82.3 | 18835, 18645 | 5008, 4843 | the libraries load from beside the program; 110 presents with it on per ten lines |
| fsrgate-1, fsrgate-2 (the same + gate + budget following) | 83.7, 74.9 | 18718, 18841 | 4860, 4923 | 0 s over the budget in both; -1 ran beside a disk search by the controller |

The pipeline cache was warmed by another session between the seventh round and
this one, so these runs are not compared with earlier ones. With frame
generation on, the layer stays under the budget without the gate turning
anything down (texture room 80%); the gate's own effect is not shown by these
runs. Screenshot of fsrgate-2 at 90 s: clean, counter 13.9 real and 27.8 shown.
Verdict: frame generation by default is confirmed. The gate shows no effect
with frame generation on: the runs with and without it cover the same ranges
(74.8 to 83.7 ms; 4843 to 5008 MB). It stays off until it is tried with
another program holding card memory.
