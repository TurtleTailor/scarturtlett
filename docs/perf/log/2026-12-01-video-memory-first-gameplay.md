# Video memory when a real title starts to play: where it went, and what changed

Date: 1 December 2026. The figures below are from **a real-title run by the controller, release build, RTX 3050 6 GB
(laptop), through `scarturtlett play --gpu d3d12` with the console profile of the smaller console, a settings file asking
for a 1920x1080 display, scripted input and a frame line written every frame**. The run's files are outside the repository
(a folder of the controller's measurement root: the per-frame metrics file, one JSON line a frame, and the log), and
nothing from the title is copied here: no names, addresses, hashes or shader data, and the counts of resources are the
layer's own books. This entry was written by the implementer of the change, who ran no title.

**Verdict: to be confirmed by the next run.** The analysis (the first two sections) is of the run above and is firm. Every
change after it is tested on doubles and fakes, and on the adapter only for what a GPU test can say (the last section);
none has been measured against a title. What the controller should look at is listed at the end.

## Hypothesis

The picture went black when gameplay began because the books reached their line before gameplay asked for anything, and
from then on **everything** was refused, including what is never worth refusing (a pipeline is a few KB, a descriptor heap
is a view table, a target is the picture itself). The line was a fixed 90 percent of the budget; the budget, in this run, was
5.19 to 5.49 GB, so the line was 4.67 to 4.94 GB, and the books held 4.73 GB at the end. Of that, what is not a texture
(render targets 1.96 GB, buffer shadows 0.65 GB, rings 0.17 GB) was 2.77 GB: **textures could have 1.9 GB**, and the title's
draws needed more than that at the level of detail the title keeps in memory. Three changes follow from the data, each of
which is a hypothesis for the next run:

1. A refusal of a block that is small, or that is a render target, costs more than the memory it saves: **do not refuse
   them** (counted, kept in the books at real size).
2. A line that is a share loses a tenth of a larger card and keeps too little on a smaller one: **the budget less a margin**.
3. A texture that does not fit whole can have fewer levels: **admit by level**, so a draw samples a lower level instead of
   being skipped, and give the room back from textures nobody is drawing.

## What the run shows

Source of every figure: the per-frame metrics file of the run above (1,971 frames), read frame by frame. Kinds are the books'
(`mirror` is the buffer shadows, which are registered as the nearest kind the authority has).

### Where video memory went, by kind, over the run

| Frame | Draws | Targets | Shadows | Shown textures | Rings | Registered | Line (90%) | Refusals |
|---|---|---|---|---|---|---|---|---|
| 1 | 0 | 240 MB in 26 blocks | 183 MB in 3 | 0 | 166 MB in 7 | 589 MB | 4,938 MB | 0 |
| 200 | 11 | 606 MB in 309 | 313 MB in 221 | 6 MB in 11 | 166 MB | 1,091 MB | 4,938 MB | 0 |
| 600 | 4 | 1,977 MB in 771 | 644 MB in 361 | 82 MB in 33 | 166 MB | 2,869 MB | 4,938 MB | 0 |
| 1150 | 8 | 1,981 MB in 775 | 644 MB in 366 | 245 MB in 87 | 166 MB | 3,036 MB | 4,938 MB | 0 |
| 1265 | 10 | 1,957 MB in 778 | 645 MB in 374 | 410 MB in 164 | 166 MB | 3,178 MB | 4,938 MB | 0 |
| 1266 | 10 | 1,957 MB in 778 | 645 MB in 374 | 2,042 MB in 723 | 166 MB | 4,810 MB | 4,672 MB | 0 |
| 1300 | 10 | 1,957 MB in 778 | 645 MB in 374 | 2,006 MB in 701 | 166 MB | 4,774 MB | 4,676 MB | 6,345 |
| 1971 | 2,143 | 1,957 MB in 778 | 650 MB in 385 | 1,961 MB in 694 | 166 MB in 7 | 4,734 MB | 4,719 MB | 261,323 |

(MB are 10^6 bytes here, as the metrics file counts them. The budget the system gave was 5,487 MB until frame 1265, then
5,191 MB in frame 1266 (the system took 296 MB of it in the same frame as the stampede below), and between 5,191 and 5,260 MB
from there to the end: a fixed share of it moves with other programs.)

What the table says:

- **Targets are 41% of everything, and they are made in three bursts**, not a few at a time: 282 blocks (368 MB) in frame 121,
  461 blocks (1,337 MB) in frame 423, and a handful more later. They went down twice, by one block each.
- **Shadows are 14%**, in two bursts that go with the target bursts (218 blocks, 130 MB, at frame 121; 138 blocks, 331 MB, at
  frame 423).
- **Textures stampeded in one frame.** Frame 1266 made 559 textures, 1,632 MB, with **10 draws in the frame**: the frame took
  617 ms. No draw wanted them: the descriptor mirror's sweeps resolve every slot of the title's heaps and a slot that names a
  texture makes the host texture (`view_swept` is 3,465 slots a frame on average, 6.8 million in all). They fitted under the
  line of the frame before (4,938 MB), and the system took 296 MB of the budget in the same frame, so the books were at 4,810
  MB against a line of 4,672 MB when the first refusals came three frames later (428 in frame 1269). An admission that
  starts every sweep-made texture at a coarse level would have taken a small part of that.
- **Gameplay began at frame 1958** (4,510 draws and 11,335 dispatches in the frame, against 9 or 10 the frame before; the
  frame took 34.6 s). By then every request was over the line: textures refused 90,483, shadows 121,128, **pipelines 45,857
  (each a draw skipped)**, view heaps 282 and target views 198. The run made 12 pipelines before frame 1259 and 6 more in
  the first gameplay frame; the first pipeline refused for memory was in frame 1439 (the books 60 MB over a line of 4,676
  MB), so a few KB of pipeline were refused for want of the memory the textures had already taken.
- **The books kept 140 MB more than the system counted**: at the end the system said the process used 4,594 MB and the books
  held 4,734 MB. The rings (166 MB) are host memory: the books count them against the video line, which is conservative by
  the size of the rings and is kept (the spec lists the ring among the residents the line comes off).

### What the targets are

The metrics line of this run carried a count and a size per kind only, so **the descriptions of the 778 target blocks are not
in it**. What the figures allow:

- Their size, from the growth of the books: 26 blocks of 240 MB at frame 1 (9.2 MB each: display-size colour targets at
  1080p are 8.3 MB), then **752 blocks of 1,717 MB, 2.3 MB each on average**. A display-size target at 1080p is 8.3 MB, so
  at most 207 of the 752 could be display-size and the rest would have to be nothing: **the bulk of the targets are smaller
  than the display**, and the 1080p display the run asked for is not what the 1.96 GB is made of.
- 461 blocks in one frame at 2.9 MB each and 282 at 1.3 MB each look like **chains and sets** (the levels of a few textures
  written by shaders, arrays of slices, shadow atlases), not a few large screens; whether they are depth, multisampled,
  mipped, arrays or compute-written is what the breakdown below will say.
- The display default (item 6) cannot be what reduces them in this run: the run already asked for 1920x1080. It reduces the
  26 display-size blocks, which are 240 MB at 1080p and would be about 960 MB at 3840x2160.

### What changed in the books line, so the next run says it directly

Each frame line of the next run carries, for **render targets and shown textures** (both) and **buffer shadows** (size
classes only), the count and the bytes by size class (`le64k`, `le256k`, `le1m`, `le4m`, `le16m`, `le64m`, `le256m`,
`gt256m`) and, for targets and textures, by shape: `plain` (one level), `mipped`, `array`, `volume`, `depth`, `msaa`
(multisampled) and `uav` (written by shaders). The names are `target_size_le4m_blocks`, `target_shape_depth_bytes`,
`tex_shown_shape_mipped_bytes`, `mirror_size_le1m_blocks` and so on, and the same numbers are in the books line of the log.
It also carries `texture_line` (what textures may fill: the line less everything that is not a texture), `texture_held`,
`always_blocks`, `always_bytes`, `always_grants`, `over_line_grants` and `over_line_max` (blocks granted whatever the line
said, and how far over it they took the books).

## What was changed

1. **Small things are never refused** (`Books::lease_exempt`, `Authority::register_always`): pipelines and root signatures,
   the swap chain's descriptor heap and composition pipeline, the minimum of the upload and read-back rings. They stay in the
   books at their real size and count against what is asked after them; `pressure()` never lists them; they are counted.
   Descriptor heaps of the mirror (`views.rs`) are still judged against the line, because the file is another
   implementer's: the exact change is in "What the descriptor mirror needs" below.
2. **The line is the budget less a margin** (`gpu.budget_margin_mb`, default 512; `gpu.budget_line_percent` is now a ceiling,
   default 100). On the reference PC at the budgets of this run that is 4.65 to 4.95 GB against 4.67 to 4.94 GB before: **the
   same line, on purpose** (512 MiB is about what 10 percent was on this card, and nothing measured says another margin is
   better), so what makes room in this run is not the line but the three other changes; on a card with a larger budget the
   margin keeps more than a share does. The non-texture residents come off the
   line because they are in the usage: `texture_line` says what is left for textures. The rings are made first, at the size
   the line gives down to their minimum, and the minimum is never refused. A refusal is still a moment (judged afresh at the
   next request). **When the process is at or over the system's budget, free space inside committed blocks does not count**
   (`Authority::note_block_room`; nothing holds such blocks yet).
3. **Render targets are never refused for memory** (the texture store and the swap chain ask the books for them exempt, and
   the books count them; another part that leases `Kind::RenderTarget`, the aliaser of render targets on physical pages that
   main has, is judged against the line unless it asks the same: its test that a chunk the line cannot hold is a refusal still
   says so), and **textures give the room
   back**: after a target (or anything else granted over the line) the head of the next plan makes idle textures smaller,
   until what is coming back covers the excess. The rule, in one paragraph: *targets are admitted and counted, never
   released while the title may need what is in them, and paid for by textures; a new texture is admitted only under the line
   less everything that is not a texture.* Releasing idle targets (and making them again on the next use) is not done: it is
   safe only when the title does not need their contents, the two signals that say so (the discard flag of the enhanced
   barriers, which the translation parses and drops, and "cleared before use", which nothing records) are not available here,
   and a history buffer would come back as nothing. What is built is the part that cannot lose anything: admit, count
   (`target_*`, `always_*`, `over_line_*`) and squeeze textures. If the next run shows the books over the line for long with
   nothing idle to give, that is the evidence to build the other half.
4. **Texture admission by level** (`SimpleTextures`, `gpu.texture_levels`, default on). A texture the title fills that the host
   view can show from a later level may be held with only the levels there is room for. It is made at the finest level the
   books have room for and no finer than its views ask; a texture nothing draws (a sweep) at 256 texels or less on its longer
   side; bigger levels come when a draw samples it and there is room, in a bigger copy that is given to nobody until all of
   it is uploaded, so a draw never samples a level that was not uploaded; idle textures give levels back first when room is
   needed. The rules, the numbers (2 idle frames, 32 textures a head, 120 frames of patience) and what it does not do are in
   `docs/gpu-model.md` 7.5. The numbers are starting values and none of them is measured.

5. **The display the output lists depends on the console profile.** With `display.width` and `display.height` at their new
   default of 0 the output lists 1920x1080 to a title that runs as the smaller console (the profile `play` runs as unless
   told otherwise) and 3840x2160 to one that runs as the larger; a value in the settings overrides either. Source: the local
   cross-check of the graphics interface (finding 4, outside the repository): a title takes the resolution of its display
   plane and its output passes from the mode list, the smaller console's guidance is to render at 1080p to 1440p and let the
   hardware scale, and a 1080p entry takes about three quarters off the output-sized memory (56% for 1440p) at no cost in code.
   **The memory effect is not measured here and is to be measured by the controller's next run**, with the default and with
   `display.width = 3840` and `display.height = 2160`, comparing `target_bytes` and the new `target_size_*` fields at the
   same frame. What this entry's own run says about it: that run already asked for 1920x1080 through settings, so its 1.96
   GB of targets is *with* the 1080p default; the change is a saving for a run with no settings file, and it cannot be what
   closes the gap in a run that already had it.

### What the descriptor mirror needs (`views.rs`, `submit.rs`: not touched by this change)

The two files were being changed by other implementers while this was made; these are the lines, against main at `62e7a40`
(the raw-memory shadows and the aliaser of render targets merged); a trial merge of this branch into it had no conflict, and
its `st-gpu` and `st-mem` tests and clippy passed. Until they are made, the textures are held by what the books allow (`host` is a draw
that wants every level: whole while there is room, coarser when there is not, and idle ones give levels back), the descriptor
heaps are judged against the line as before, the margin is the default one (`gpu.budget_margin_mb` is not read) and
`gpu.texture_levels` does nothing (the levels are on).

- `views.rs`, `make_heap` (main line 1782): `.lease(Kind::StreamRing, bytes)` becomes `.lease_exempt(Kind::StreamRing,
  bytes)`. A view heap is a table of views: a draw whose heap is refused is skipped, and in the run 282 were. (The 198 target
  views that were refused were the books refusing targets, which are granted now.) The test `a_heap_of_targets_and_a_heap_nobody_will_give_are_errors_that_leave_nothing_behind` asks for a refusal by
  the books at 16 KiB: that step has to go (a heap is never refused for memory), and the host's own refusal before it stays.
- `views.rs`, `build` (main line 2248): `base_level: 0,` becomes `base_level: tex.base_level(),`. This is the clamp: the host
  view of a copy that holds the levels from `base` on counts its levels from there (`views::from_base` does it for shader
  views of a two-dimensional texture, and leaves the others as they are, which is why the store holds only those).
- `views.rs`, `resolve_texture` (main line 2141) and the `resolve`/`slot` that call it: take a `drawn: bool` (true from
  `ensure_table`, which a draw calls; false from `sweep`) and ask `self.deps.textures.host_for_view(plan, info, need,
  ViewAsk { first_level, drawn })` in place of `host_texture`, with `first_level` from the record:
  `match &record { ViewRecord::Shader(Some(words)) => victory_gfx::footprint::first_mip(words), _ => 0 }`. This is what makes a
  sweep cheap: without it every slot a sweep resolves is a draw to the store.
- `submit.rs`, `D3d12Backend::create` (main line 1529): `Books::for_host(&host, options.host.line_percent)?` becomes
  `Books::for_host_with(&host, options.host.books_settings())?`, so that `gpu.budget_margin_mb` and `gpu.budget_line_percent`
  are read (`for_host` keeps the default margin).
- `submit.rs`, where the texture store is made (main line 1638): `.with_levels(self.options.levels)` after
  `SimpleTextures::new(TextureDeps { .. })`, with `levels: options.host.level_policy()` added to `BeginOptions` (`gpu.texture_levels`).

## What was tested, and where

Unit tests on the doubles and fakes of the crates: `st-mem` 391, `st-gpu` 601 and `scarturtlett` 364 (the command line's own)
and the other test files of the three, all passing; policy and clippy clean. New in them: the line as the budget less a margin
and a ceiling share, the blocks granted whatever it says (never listed by `pressure()`, counted, released whole), free space in
blocks counted only under the budget, the breakdown by size class and shape, the rings made at the largest half that fits with
an exempt minimum, the level rules of the texture store (the levels a layout allows, the finest that fits, only the levels it
holds uploaded, a bigger copy begun when room comes and given only when all of it is in, idle textures giving levels back and
what is coming back not asked for twice, a draw's recent textures left alone, a use that needs every level, the hints of
`ViewAsk`, textures that are whole or refused, the policy off, a copy given up after 120 frames), targets granted over the
line and squeezing textures, and the display default by console profile.

On the adapter (RTX 3050 6 GB laptop, this machine, one run after the last change, `--ignored --test-threads=1`):
`st-gpu` 39 of 39, the backend test 1 of 1, `st-mem` 2 of 2. Changed there: a pipeline is made with the books over the line and
counted (it was a refusal that is not remembered); a frame is shown with the books full and only its shot waits for room (it was
a frame skipped for a moment); the books read the adapter and the line is the budget less the margin. New there: a texture
that the books have room for only from level 1 on is held from there on the card, uploaded and read back pixel exact, the debug
layer silent; when room comes a bigger copy is brought up beside it, is the texture a plan later, and reads back pixel exact in
every level.

## Known limits

- **A new texture is refused when the books are over the line and nothing is idle** (its draws are skipped, counted, until
  room is back): the smallest copy of a new texture is judged like anything else. If the next run shows it, the smallest copy
  can be granted whatever the line says up to a total (the way a ring's minimum is).
- **Room made by giving levels back comes back late**: the old copy is freed when the last holder lets go, and the descriptor
  mirror holds one for each slot made on it until the slot is made again (a sweep does that a few thousand slots a frame).
  What is coming is counted so that it is not asked for twice, for 120 frames.
- **The two hints are not wired** (`views.rs`): until they are, a sweep is a draw to the store, so every texture a sweep
  resolves is made as fine as there is room for, and the room comes from idle textures afterwards. That is the same stampede
  of frame 1266, held under the line instead of past it; the saving of making them coarse needs the hint.
- **Only plain two-dimensional textures with a chain are held by level**: the host view clamp that exists
  (`views::from_base`) is for those, and the layouts with swizzled tails limit which levels a copy may begin at. Arrays, cube
  maps, volumes and single-level textures (and what is smaller than a level or two) are whole or refused as before.
- **No reserve for targets.** The other forks hold back room for targets while they grow (768 MB on a card of 5 GB or less,
  let go 20 s after they stop growing, as the controller's read of them says; nothing of their code was used here) so that a
  burst of targets does not find the card full of textures. Here the targets
  are granted and the textures give the room back after them, with the lag above; `over_line_max` in the next run says how far
  past the line a burst took the books. If it is large, a reserve is the next step. Not done: a retry after the host's own
  out-of-memory answer, and a residency priority (it is not used: on placed resources it removed the device in a fork).
- **Starting values, none measured**: the margin (512 MiB), 256 texels for a texture nothing draws, 2 idle frames, 32 textures a
  head, 120 frames for a copy that is coming back or being brought up.

## What the controller should look at in the next run

- `texture_line` against `texture_held` over the run, and `over_line_grants` / `over_line_max`: how far targets and
  exempt blocks push the books past the line, and for how long.
- The new breakdown of targets (`target_shape_*`, `target_size_*`) at frames like 121 and 423: what the bursts are.
- `refusals`, `textures_refused_memory`, `pipeline_skip_budget_refused` (should be 0), `view_heaps_refused`,
  `view_targets_refused`, and the frame time of the frame where gameplay begins.
- The DXGI `in_use` against the `budget` of the system, as before: with a margin of 512 MB the books are meant to stay
  under it; if the system's own figure goes over the budget, raise `gpu.budget_margin_mb`.
- The levels: `texture_levels_coarse`, `_grown`, `_swapped`, `_growth_refused`, `_demoted`, `_demoted_bytes`, `_promoted`, and
  `tex_shown_bytes` against the `textures_made_bytes` of the run before (4.1 GB made, 1.96 GB held at the end).
- The A/B: the same route with `gpu.texture_levels = false` and, for the display, with `display.width = 3840` and
  `display.height = 2160`. A change that is not measured is a hypothesis.
