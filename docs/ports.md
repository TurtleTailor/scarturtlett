# Ports into this tree

What was taken from sibling forks after the import of this tree, and where
it lives. Each entry: what, from where, licence, and what was changed on the
way. The licence of every entry is GPL-3.0-or-later, the licence of this
tree and of the sources.

**Names.** This log was written while the crates were still called
`victory-*` and the command line `victory`. In this repository those are
now `scarturtlett-*` (`crates/scarturtlett-gpu`, `crates/scarturtlett-hle`,
and so on) and `scarturtlett` (`apps/scarturtlett`, executable
`scarturtlett.exe`). The entries below keep the old names where they say what
the code was at the time, and where they give a path inside a fork's own
repository (VIctory, VIctory-NVIDIA, VIctory-Belobug-AMD, fxceless/victory-fork
and the others), which keeps its names. The `VICTORY_*` switches are unchanged.

## Process memory lines (`procmem`)

**What.** The diagnostic that says where the process's RAM goes, in every
build: `procmem: process memory: ...` every five seconds and `host: memory
now: ...` once a second.

**From.** github.com/trustno1-coder/VIctory-NVIDIA, the checkout at
`f5c3d243`:

- `crates/victory-gpu/src/procmem.rs` (the walk of the address space, the
  census, the line, the counters of `XMemAlloc` blocks and sections). The
  commits of `origin/main` that touched that file are those of
  `git log origin/main -- crates/victory-gpu/src/procmem.rs` in that
  repository at that checkout.
- `crates/victory-gpu/src/host.rs`: `memory_now` and its call in the sweep,
  and the call of `procmem::line` in the frame-rate line's five-second part.
- `crates/victory-hle/src/modules/xmem.rs`: the three counter calls
  (`heap_block` made and freed, `section_made`).
- `crates/victory-gpu/src/shadow.rs`: `live_copies`.
- `crates/victory-gpu/src/copystat.rs`: `process_memory` and `system_memory`
  are the ones in `procmem` now, as in the fork.

**Same as the fork.** The text of both lines, the field names, the counters
(shader containers, translated shaders, host copies of title memory, `XMem`
heap blocks, the pipeline library's file, staging of textures, upload buffers
held by lists, sections made), the period (five seconds, started from the
frame-rate line, on a thread of its own, one walk at a time) and the
switches: `VICTORY_PROCESS_MEMORY=0` leaves the lines out,
`VICTORY_PROCESS_HEAPS=1` adds the process heaps' retained free blocks,
`VICTORY_CARD_BREAKDOWN` adds the host textures to `memory now:`.

**Different here.**

- The fork's `memory now:` breakdown also names the aliased render targets;
  this tree has no aliasing, so it names the host textures and the free
  texture blocks only. When the card's memory is not known the line says so
  where the fork prints zeros.
- New: the `procmem: shared memory:` line, beside `process memory:`. It gives
  the system's own account of the card's memory and of the PC's memory shared
  with the card (DXGI `QueryVideoMemoryInfo`, local and non-local groups) and
  what this layer knows it put in the PC's memory, alive, by kind: upload
  buffers (of them the lists' scratch chunks, the lists' other buffers and the
  texture staging), read-back buffers, buffers in system memory (of them the
  host copies of title memory and the card copies that lie in the PC's
  memory), and textures placed in the PC's memory
  (`VICTORY_TEXTURES_IN_PC=1`). Buffers are counted by a small COM object each
  carries as private data and that counts it down when the system lets it go
  (`procmem::tracked`, called from `Host::upload_buffer`,
  `Host::read_back_buffer`, `Host::shared_buffer` and the three places where a
  card copy is made in the PC's memory). The same line counts the committed
  render-target, depth and unordered-access textures alive and their bytes
  (`procmem::target_made` and `target_gone`, called from `HostTexture`), to size
  a port of render-target aliasing.

## Render targets on physical pages (`VICTORY_ALIAS_TARGETS`)

- **Where**: `crates/victory-gpu/src/alias_rt.rs` and `crates/victory-gpu/src/alias_rt/`
  (`plan.rs`, `store.rs`, `owner.rs`, `gpu.rs`, `gpu/tests.rs`); call sites in
  `resource.rs` (`host_texture_made`, `hosted`, `HostTexture::new_aliased`,
  `targets_room_kept`), `host.rs` (`HostList::transition`, `HostList::prelude`,
  `HostList::reset`, the log line), `inplace.rs` (`alias_pages`,
  `title_memory_pages_freed`, the release and remap hooks) and
  `crates/victory-hle/src/modules/xmem.rs` (`XMemFreePhysicalPages` tells the freed
  pages).
- **From**: `crates/victory-gpu/src/alias_rt.rs` of
  https://github.com/trustno1-coder/VIctory-NVIDIA (GPL-3.0-or-later, as the origin
  states; the file has no licence header of its own), as it stands in the checkout
  the project keeps for study (`ListAliasTracker` and `OwnerTable` included). The
  commits that matter, as the project's study notes record them
  (`bench/research/rt-aliasing-port-notes.md`, `bench/research/commit-mining-nvidia.md`):
  - `6ba7fa820cc0dc1211883872c82e8292d6a0df5e` (Mikael Järvinen, 2026-11-28,
    "gpu: physical-page transient RT aliasing, lazy depth-UAV twins, and unmapped RT
    reclamation"), the file as first written;
  - `f4665d33` and `955d8535` (#2042), aliased render targets as an opt-in switch;
  - `d17fd452` (#2591), overflow tiles recycled instead of growing 4 MiB heaps;
  - `7db15942` and `34327d9c` (#3804), residency priority for the aliased targets'
    heaps.

  (`git log --oneline -5 origin/main -- crates/victory-gpu/src/alias_rt.rs` on the
  study clone could not be run from the worktree this was written in, which the
  tooling confines to its own repository: the hashes above are the ones the notes
  name. Check them against that log before the next release.)
- **Also from**: this repository's own clean-room foundation, which restates the
  same scheme (`crates/st-gpu/src/d3d12/alias.rs` and `alias/`): `alias_rt/plan.rs` is
  that `plan.rs` with the `Reason` import changed, `alias_rt/store.rs` and the
  eligibility checks in `alias_rt.rs` are written again from `store.rs` and `alias.rs`
  for the Slim_Shady tree's keys (a section handle and a page's place in it, where
  the foundation has global page numbers) and without its budget leases (this tree
  has no books; the chunks' bytes are added to `targets_room_kept` instead).
- **Kept from the original**: the idea and its constants (reserved texture in the card's
  64 KiB tile layout, tile `i` on page `i`, heaps of 16 MiB = 256 tiles keyed by
  section and page, a pool of 4 MiB heaps for up to 32 extra tiles, sections over
  2 GiB left alone, heap tier 2 and tiled tier 2 needed, 2D single-sample textures
  of 64 KiB or more), the order of standard mips and packed tail in the mapping plan,
  `coalesce_runs`, the shape of the `UpdateTileMappings` calls, the aliasing barrier
  (no resource before, the texture after), the per-list tracker of which target used
  which pages and the table of last writers across lists, release of a section's
  chunks when the title frees it, and the switch name.
- **Changed**:
  1. *Initialisation after the barrier.* The original recorded the aliasing barrier
     and nothing else; Direct3D 12 asks that a render, depth or unordered-access
     target made live by one is discarded, cleared or fully copied before it is drawn
     to or read (its own commit log marks the question as unverified). Here the
     take-over is recorded as barrier, transition, `DiscardResource`, in that order
     (`owner::recipe`), in the list for a take-over inside it and in the prelude for
     the first use of a list; a copy into the target initialises it and gets no
     discard; a read never gets a barrier.
  2. *Lives that overlap.* The original shared tiles for the whole life of the host
     texture. A target that is read after another target wrote its pages (checked
     in the list and, against the table of last writers, at submission in the order
     the lists run) is given a heap of its own and stops sharing, which is the
     committed texture's behaviour; so is a target the title remapped under (the
     pages its address shows changed) and a target whose pages turn out to be no
     pages (`Target::demote`).
  3. *No unmapped tile.* The mapping plan is built and checked against the tiling
     before any heap or overflow tile is taken: it must cover every tile exactly
     once, or the layout is refused and counted (the original guessed the place of
     the packed tail of later array slices, took overflow tiles first, and on a
     mismatch returned without counting it).
  4. *Counted refusals.* Every fallback to a committed texture is counted under its
     reason (twenty reasons, `alias_rt::Reason`), and the log line says them.
  5. *Release by pages.* Chunks go when the title frees their pages
     (`title_memory_pages_freed`, from `XMemFreePhysicalPages`) as well as when the
     section goes; a texture keeps the chunks it stands on alive (`Arc`).
  6. *Queue.* The mapping is made on the host's direct queue, as `tiles.rs` does,
     ordered before every later submission, with no copy queue and no CPU wait.
  7. *Depth with a colour twin* (a depth texture shaders also write) is not aliased:
     the copies between the two do not follow aliasing barriers.
  8. *Accounting.* A target on shared tiles counts as no bytes of its own; the chunks'
     bytes are added where the tree weighs the card's use by kind
     (`targets_room_kept`, the memory line); the reserved texture is not marked for
     residency priority (a heap may be; a reserved texture may not).
- **Tests**: the pure parts (eligibility, page and chunk keying, plan, overlap rule,
  barrier and discard order, counters) run with `cargo test -p scarturtlett-gpu --lib
  alias_rt`; two GPU tests are `#[ignore]` and run with `-- --ignored` on a machine
  with a GPU (debug layer on, no errors expected).
- **Switch**: `VICTORY_ALIAS_TARGETS=1` turns it on; unset or `0` off (the default
  until it is measured; `play` set `1` from 2026-12-01 and sets `0` again since
  `docs/perf/log/2026-12-05-alias-targets-blocks.md`: black blocks in the open world with
  it on, cause not found). `2` is `1` without the discard (the barrier alone) and `3` is
  what the original did (the barrier alone, targets share their tiles for good, no
  stale-read or remap rule; the counters still say what the rules would have found):
  they exist so that a first measurement can tell which rule a picture owes its
  artifacts to, and go when that is known. Listed in `docs/switches.md` of the
  repository when the maintainer adopts it.

## Page-pool windows and title buffers in place (`VICTORY_INPLACE_VIEW`)

**What.** The switch that places windows of title memory outside buffers
(`VICTORY_INPLACE_VIEW=1`) and title buffers (`=2`) that lie in the title's
physical page pool over the pool's own pages, so that no host copy is made
for them (`inplace::place_for`, `inplace::place_view_in`). Off when unset.

**From.** github.com/trustno1-coder/VIctory-NVIDIA, the checkout at
`f5c3d243` (`bench/fork-work/nvidia-latest`): the idea and the switch name
(`inplace::view_on`, `place_view_checked`, `place_fallback`, `Openability`,
`SectionView`, `docs/copy-bridges.md`). The fork is GPL-3.0-or-later like this
tree. Its code was read, not copied; the tests and the census text are ours.

**The same as the fork.** The name and meaning of the switch (1 windows, 2
title buffers too); the way the pages are opened: our own view of the
section's pages and `OpenExistingHeapFromAddress1` on it (never on the
title's own view, so the title may unmap and remap its views as it likes);
a placement only where the range is one run of one section (the pages in the
section in the order of the addresses, none missing); a placement let go when
the title maps other pages there (`title_memory_freeing`); no tile mapping
into such a heap, ever.

**Different here.**

- The fork's switch placed nothing in the run we looked at ("not openable
  578", 0 MB): of its first fifteen refusals every one was a window whose first
  byte lay in no view of the pool (6 of them; private or unmapped memory) or
  whose pages were partly unmapped (the other 9); none reached a call of the
  host (log `victory-nvidia-play-20261201-053626-26980.log`). Windows are cut on a 4 MiB grid,
  and many are not whole runs of one section; the new line counts the
  refusals by reason instead of one "not openable".
- One heap per placement, over exactly the pages that hold the range, and our
  view of them is unmapped when the placement goes (the fork keeps one heap and
  view per run of up to 512 MB). What is locked into the PC's memory while a
  placement stands is its own pages (the card's driver locks every page it is
  opened on, also pages nothing wrote), counted against `VICTORY_INPLACE_MB`.
  The host lets a heap go a moment after its last reference and refuses to
  unmap the view meanwhile: such views are tried again once a second
  (`inplace::tick`) and counted on the line.
- Nothing is placed while submissions are in the air (`VICTORY_LATE_WAIT`,
  `VICTORY_RELAY`): in place, shader writes are not told to the flights' rules.
  The fork declares them to its copy machinery; this tree has no such
  declaration, and the same rule as `VICTORY_INPLACE=2` applies.
- The runtime's sections stay `SEC_RESERVE`. `OpenExistingHeapFromFileMapping`
  (a section made `SEC_COMMIT` opened whole) is NOT used and the code refuses to
  contain it (`inplace::From` has no such variant, a test reads the sources):
  measured on the card (RTX 3050 Laptop, driver 610.88) it works, but each
  section opened that way kept its whole commit charge after the heap, the
  views and the handle were gone and after the process ended (+256 MB and
  +4,836 MB per run, 16 GB of commit for good). The census text and the
  probe (`VICTORY_INPLACE_PROBE`) no longer try it.
- `shadow::in_place_let_go` lets go windows longer than the 4 MiB grid (it looks
  below the change as far as the longest window ever placed) and looks at the
  tables shared, taking them for writing only where something is let go: the
  runtime asks about every page it maps, a page at a time.
- The census (`VICTORY_INPLACE_PROBE=1`) says, for the copies there are, how
  many are one run of one section, pages of more than one section, one
  section out of order, or partly unmapped.
- `examples/section_probe.rs`: the measurements, on the card, of what opening
  a view of ours by address locks and how the heap behaves with the title's
  views unmapped, remapped and made read-only; and the numbers above.

## No new texture block past the texture line (`VICTORY_POOL_GATE`), and following a falling budget (`VICTORY_FOLLOW_BUDGET`)

**What.** A new 64 MiB block of textures (`pool.rs`) is made for a texture only while the
card's memory in use as the system counts it (the free parts of the blocks are not taken
off), the block, what is kept for card copies of title buffers and what is still to come of
render targets stay within the texture line (`resource::block_room`, `resource::room_line`,
and the reserve kept free of copies, `resource::keep_free_ceiling`). Else a texture takes a
free piece of a block there is, or waits: the slot of a texture picked by index is held back
and shows what it showed. A texture a draw reads now (through a table) or a bake still gets
its block (counted). On in the code; `VICTORY_POOL_GATE=0` restores the old behaviour, and
`victory play` sets it to `0` until the game runs say otherwise (`apps/victory/src/play.rs`).
Measured here before it, on an RTX 3050 6 GB: the card at 5,214 to 5,418 MB of a budget of
about 5,180, with 1,000 MB and more free inside the blocks (the queue counts that as room, and
it goes back to the card only as whole blocks).

**From.** github.com/fxceless/victory-fork, commit `2eade68` ("no new texture block past the
texture line"), read from its diff this time (`bench/research/fxceless-2eade68-pool-gate.diff`
of the project's study folder). Licence: GPL-3.0-or-later like this tree.

**What the first port got wrong (commit `1708fc4`, written from a description).** Its gate
was asked from inside the pool's lock: `texture` held `lock(&TEXTURES)` through
`take_gated(.., may_grow, ..)`, the closure called `gate_allows`, and the first refusal
(`n == 1`, always logged) put `texture_room()` in the log's fields, which takes the same lock
(`pool.rs`, `gate_allows` -> `texture_room`). The thread waited for itself; the periodic line
(`gate_line` -> `texture_room`) would have waited too, so its last line said "0 asks held
back" and the title's watchdog ended the run some 32 s later. The three gate-on runs
(`gateonly-1`, `vram1-1`, `vram1-2`) all stop logging at the moment a block that fits no hole
is first refused: 2,778 and 2,842 MB in use with 767 + 1,092 to 1,212 MB kept against a line
of 4,709 MB (the queue said "room" there, counting the free parts of the blocks), and 4,506
MB in use against 4,596 in the third; then about 32 s of silence from the frame's thread and
the title's crash handler. The refusal never ran its course, which is why the counters said
nothing was held. The test
that fails on it is in the first commit of the redo (`1b4d7bb`: the gate's decision asked
while the pool's lock is held); in the redo the decision is made before the lock is taken
and passed in as a value (`Ripe::grow`), and a test holds the lock while the decision runs
(`pool::tests::deciding_about_a_block_does_not_wait_for_the_pool`). Also wrong, not fatal:
the pass-wide thread scope (any copy made anywhere in the pass was refused as if it could
wait), no floor of the copies the title fills (the original always makes a block below it, as
the queue always has room there), render targets weighed by what the queue keeps (given up
once settled) and not by what is still to come, a 20 ms memo of refusals, a sweep rule of
its own (idle 3 s, 256 MiB) in place of the original's weighing, and held slots made due only
when a block could be made.

**The same as the original.** The pool: `Ripe::grow` (`Yes`: a block and blocks ahead; `Must`:
a block for a texture that cannot wait, none ahead; `No`: none), `Block::room`, `Block::no_fit`
and `Pool::no_fit` (a piece that fitted nowhere is not looked for again until a piece comes
free or a block is made: waiting textures ask again and again), fullest-block-first placement
(`VICTORY_POOL_FULLEST`), blocks given back counted; `pool::waiting` around the pass's own
`host_resource` of a slot's texture (`CAN_WAIT`/`WAITED`), and no copy of its own made in a
block's place (`resource::host_texture_made`), the texture not marked refused
(`resource::hosted`); `resource::weighed` (the queue and the sweep go by the free part of the
blocks while none can be made: `blocks_full`), `block_room`, `targets_to_come`; the ray-structure
arenas (`shadow::by_address`, 64 MB each) made in the card's own memory only under 97
hundredths of the budget with the targets still to come counted (`resource::by_address_room`);
the log's blocks line (by how full, a new block's sum, made, not made, past, given back,
slots that found no place) and by-address line.

**Different here.**

- `VICTORY_POOL_FULLEST` is off unless `1` (the original's launcher keeps first fit; the
  switch is on in its code). While the card is over a budget the layer follows (below) it is
  on.
- The original holds a waiting slot with `Told::Later` (looked at after 1, 2, 4 ... frames);
  here `Told::Held` for about half a second of frames (`draw::gate_wait`), which this tree has
  for "no room on the card": it does not count as "waiting for its memory", and the slots
  come back at once when the card has room and a block may be made (`draw::holds_come_back`),
  as the earlier port had it; those held for no room come back at their frame while the gate
  is shut.
- A texture made from its small levels for want of room (`VICTORY_SMALL_WHEN_FULL`) waits for
  a place the same way (it is cut from a free piece or waits), where the original has none.
- The line of a block is `room_line` and the reserve ceiling (`keep_free_ceiling`) of this
  tree; below the floor of the copies the title fills (`texture_floor_bytes`) a block is
  made, as `room` is true there. Not weighed with `VICTORY_TEXTURE_BUDGET_MB`.
- Aliased render targets (`VICTORY_ALIAS_TARGETS`): the arithmetic uses the system's own
  count of the card, and the targets still to come count what the chunks hold once
  (`alias_rt::allocated_bytes`).
- `memory.rs` of this tree has no arena room test of its own (the original's `card_room`):
  its arenas come through `shadow::by_address`, which is where the rule is.
- Not ported: the original's `VICTORY_POOL_FULLEST=0` in its launcher (see above).

**Following a falling budget (`VICTORY_FOLLOW_BUDGET=1`; ours, off unless set).** Another program
takes card memory and the system lowers the process's budget (seen: 5,233 to 4,842 MB, at
5,335 MB in use, with GPU time per frame 42-47 to 56-71 ms); nothing looked at it. `budget.rs`
looks at the budget and the use (`Host::video_memory`) where the tree already does: once a
submission in the sweep and once a second in the pool (the system's notification of a budget
change would tell the same a moment earlier and needs a thread; the polls are already
there). While the card's use is over its budget:

- no block is made for a texture that can wait (`BlockRoom::Over`), also with the gate off,
  and below the floor of the copies the title fills one is (the floor is a starvation guard);
- no empty block is kept (`pool::spares`) and pieces go to the fullest block first, so that
  the emptiest block drains and goes back;
- the sweep (`resource::let_go_idle`) lets copies idle 1.5 s go, the bytes the card is over
  plus 128 MB less the pieces given back that still rest (`budget::sweep_need`, `budget::rule`);
  it takes only copies no list not yet reset names and no slot views, as always. Its
  candidates are ordered by what the block of each holds, the emptiest block first, and copies
  in no block of the pool (committed ones, whose memory goes back at once) before them
  (`resource::drain_order`; the pool notes the block of each texture only while the switch is
  on, `Pool::owners`, `pool::blocks_held`).

Limit, measured before any of this: the pieces freed return card memory only as a whole block
empties, and 1,000 MB were free inside the blocks while the card was 500 MB over. Copies used
within 1.5 s, or held by a slot, do not go, so a scene that uses everything it has made
cannot be brought under a lowered budget this way. The counters say whether it was enough
(copies let go for it against blocks given back while over, and the use itself).

**Counters (every five seconds).**

- `texture blocks`: blocks and the MB free, by how full (under a quarter, a half, three
  quarters, fuller, with the MB they hold), the sum a new block is weighed by against its line
  and the answer with its reason, blocks made, asks for a block turned down for want of room,
  blocks made without room for textures that could not wait, blocks given back (and of them
  while over the budget), looks of the pass at slots that found no place (since the last line,
  since the start).
- `the texture queue's room`: as before, and what the gate raised it to while no block can be
  made.
- `host copies of textures the sweep let go, by reason`: the gate's ("room made inside the
  texture blocks") and the budget's ("the card over the system's budget").
- `following the card's budget`: the budget now and the lowest seen, falls of 64 MB or more,
  times over, most MB over, seconds over, looks of the sweep that let go for it and the copies
  and MB, asks for a block turned down while over, blocks given back while over.
- `title memory by address made`: pieces and MB in the card's own memory and in the PC's.

**Tests.** `cargo test -p scarturtlett-gpu --lib pool::`, `budget::`, `resource::tests::a_block`,
`resource::tests::while_no_block`, `resource::tests::title_memory_by_address`,
`resource::tests::the_sweep_says_why`, `draw::tests::held_slots`, `draw::tests::only_a_slot`.

## Keep part of the card's budget free of texture copies (`VICTORY_TEXTURE_KEEP_FREE_MB`)

**What.** 512 MB of the card's budget stay free of host copies of textures: new
copies are made only while the card's memory in use, as the system counts it, is
at most the budget less that (`resource::room`), no new texture block is made
past it (`resource::block_room`, the gate's line), and the sweep lets copies idle
5 s go down to it (`resource::let_go_idle`). `VICTORY_TEXTURE_KEEP_FREE_MB=0`
turns it off; default 512, at most 8,192.

**From.** github.com/trustno1-coder/VIctory-NVIDIA, commit `3fed39f8`, read as it
stands in the checkout at `f5c3d243` (`resource.rs` `keep_free_bytes`,
`dynamic_texture_cap`, `soft_keep`; the commit's own diff was not readable, see the
entry above). The commit was written after a run on an 8 GiB card went to 7,845 of
7,092 MiB (copies 5,807 MiB) and ended with 0x8007000E and 0x887A0007. Licence:
GPL-3.0-or-later (that repository's LICENSE is the GNU GPL version 3).

**The same as the original.** The switch, its default (512 MB, 0 off, 8,192 at
most), the rule that copies are held to the budget less the reserve, and the
sweep taking idle copies (5 s) down to it.

**Different here.**

- The original admits "first uploads" (slots that never had a host copy) past the
  texture line within an allowance and checks the reserve there
  (`room_for_first_upload`, `FirstUpload`); this tree has no such allowance, so the
  reserve is checked in `room` itself, which every new copy asks.
- The original weighs the host copies' bytes (`HOST_TEXTURES`) against
  `budget - keep - (used - HOST_TEXTURES)`, which is `used + upload <= budget - keep`;
  here it is the system's use directly (`over_free_line`), so the render targets on
  the title's physical pages are counted once, as the chunks' memory (`alias_rt`
  heaps) the system counts, and the reserved textures not at all.
- Never more than half the budget (a reserve of 4 GB on a 6 GB card would turn every
  copy down).
- What the sweep takes is lowered by the bytes of pieces given back that still rest
  in the blocks (`pool::resting_bytes`): they free no card memory until whole blocks
  go, and counting them again made the sweep take the same bytes again each look.
- With `VICTORY_POOL_GATE` the reserve is also a ceiling of the gate's line
  (`resource::keep_free_ceiling`).
- Counters (log line `texture reserve (VICTORY_TEXTURE_KEEP_FREE_MB)`, every five
  seconds): MB of the budget free now and whether the card is over the reserve, asks
  for room it turned down, looks of the sweep that went down to it and the copies
  they let go.
- Tests: `cargo test -p scarturtlett-gpu --lib resource::tests::the_reserve` and the two
  after it.

## The end of each block of small textures is never cut (`VICTORY_POOL_SMALL`)

**What.** With textures of 64 KiB and less placed at multiples of 4 KiB in their
block (`VICTORY_POOL_SMALL`, the code's default, which `victory play` sets to `0`),
the last 64 KiB of each block of textures made are never cut (`pool.rs`
`guard_for`, `Pool::guard`, `Block::usable`). The device losses that kept that
placement off read up to 8 KiB past a small texture's piece; between pieces such a
read lands in the next one's memory, and at a block's end it now lands in the
guard, never past the heap. The report that kept the placement off, and the saving
it was kept for (about 800 MB less on the card on an RTX 2060 in NVIDIA's notes; 81,000
textures in 4.7 GB of blocks against 45,000 in 5.5 GB in Victoire's), are in the
`small_placement` doc comment of `pool.rs` and in the project's mining notes
(`bench/research/commit-mining-others.md`, item 4).

**From.** github.com/trustno1-coder/Victoire-NVIDIA (the repository the project
keeps as `Victoire-NVIDIA`), commit `7e90e6f` (`Pool::guarded(.., 64 KiB)` for the
blocks of small textures) with `b9673e3` and `1714920`, read as `pool.rs` stands in
the checkout (the commits' diffs were not readable here). Licence: the repository's
LICENSE is the GNU GPL version 3 (GPL-3.0-or-later as this tree).

**The same as the original.** The guard's size (64 KiB), its purpose, and that the
bytes of a block it keeps are not counted as free (`pool::texture_room`).

**Different here.**

- The original has a separate pool for small textures (`VICTORY_SMALL_TEXTURE_BLOCKS`,
  256 KiB and less) and guards only its blocks. This tree has one pool of texture
  blocks, so the guard is on every block made while small placement is on; with
  `VICTORY_POOL_SMALL=0` (what `victory play` sets) there is no guard and nothing
  changes.
- A piece longer than a block less its guard is not pooled (it is never cut, and no
  empty block is made for it).
- Each block keeps its own usable size (`Block::usable`), so that blocks made before
  the placement was switched (the A/B switch of a diagnostics build) are whole by
  their own bytes.
- Not changed: `victory play` still sets `VICTORY_POOL_SMALL=0` ("trees flashed" in the
  NVIDIA fork's notes, which is why its `play` has it off while its launcher script has
  it on); the guard is what makes `--set VICTORY_POOL_SMALL=1` worth a run.
- Counters (log line `small textures at multiples of 4 KiB (VICTORY_POOL_SMALL)`, every
  five seconds): on or off, textures placed so and their MB, blocks made with a guard,
  and pieces cut within 8 KiB of a guard (the reads past them it keeps inside the heap:
  "guard hits").
- Tests: `cargo test -p scarturtlett-gpu --lib pool::small_textures` and
  `pool::a_piece_next_to_the_guard`.

## Eviction fixes of the NVIDIA fork: what applies here

**What.** The fork's slot eviction (`VICTORY_SLOT_EVICT`, which lets go of a host
copy of a texture though a descriptor slot still shows it, and puts the slot back to
waiting) and the commits that fixed it: `055615fb` (#3848, #3829) and `2fb0d44d`
(it counts the card's use as the texture queue does, with the reserves for card copies
of buffers and render targets, and by the queue's exact line), `5a1c053f` (its search
for victims on a thread of its own, `VICTORY_SLOT_EVICT_ASIDE`), `d17fd452` (#2591:
VRAM eviction restored under host-RAM pressure), and the race fixes `e0f3e081`
(#3750: a texture whose slot is busy is kept), `846517fd` and `8c82f6e4` (the
descriptor's identity and the heap's are checked before eviction).

**From.** github.com/trustno1-coder/VIctory-NVIDIA at `f5c3d243`, the checkout
`bench/fork-work/nvidia-latest` (commit histories were not readable here; the
commits are named by the project's mining notes, `commit-mining-nvidia.md`, 1b).
Licence: GPL-3.0-or-later (the repository's LICENSE is the GNU GPL version 3).

**Not applicable here, the mechanism does not exist in this tree.**

- `5a1c053f`, `e0f3e081`, `846517fd`, `8c82f6e4`: this tree has no slot eviction
  (no `slot_evict`; `grep -i evict` finds nothing outside the aliased targets' own
  chunks). Its sweep (`resource::let_go_idle`, once a second) takes only host copies
  that nothing but their title texture holds (no list, no slot: it checks the host
  copy's references under the lock of `made`), so a busy slot keeps its texture
  already, and what it scans is the table of title textures once a second, not a
  victim search on the submitting thread of every submission. If the log's "looks for
  textures to let go" line shows more than a millisecond a look in a long run, moving
  that look aside is the thing to do.
- `d17fd452`: its other half (alias_rt overflow tiles recycled) is already in this
  tree (`alias_rt`, see that entry). Its eviction half repaired a short circuit of the
  sweep by the PC's memory pressure (`host_texture_idle_ms`, `idle_sweep_policy`);
  this tree's sweep has no such short circuit.

**Adapted.**

- `055615fb` and `2fb0d44d`: the sweep and the texture queue now weigh the card by one
  function (`resource::weighed`: the system's use, less the free parts of the
  texture blocks, plus the room kept for card copies and render targets); it was two
  copies of the same sum. Aliased render targets: the system's own count holds each
  16 MiB chunk once; `targets_room_kept` adds `alias_rt::allocated_bytes` (the
  chunks) to the targets' bytes and the reserved textures count as none.
- Counter: `host copies of textures the sweep let go, by reason` (every five seconds):
  copies and MB let go for being idle with room on the card, with the card at its
  line, for room made inside the texture blocks for the gate, and for the reserve
  kept free.
- Tests: `cargo test -p scarturtlett-gpu --lib resource::tests::the_sweep`.

## A full card makes a texture from its small levels, and grows it later (`VICTORY_SMALL_WHEN_FULL`)

**What.** When the card has no room (`resource::room`) a texture picked by index that
has no host copy yet is made from its small levels only (the first level from which on
its levels take at most `VICTORY_SMALL_COPY_KB`, 256 KiB by default: `make_small`,
`small_base`) instead of waiting, so that its slot shows it blurred and not the neutral
texture or the one it showed before. With room again the copies made small are replaced
by copies with the levels their views ask for, a part each pass (`grow_small`: at most
64 MiB of whole layouts a pass; also while the card has no room but its texture blocks
hold more than 512 MB free). `VICTORY_SMALL_WHEN_FULL=0` turns it off.

**From.** github.com/trustno1-coder/VIctory-NVIDIA, commit `38b983ea` (#2493), read as
the code stands in the checkout at `f5c3d243`: `resource.rs` `small_when_full`,
`make_small`, `grow_small`, `small_base`, `small_room`, `Hosted::small`, the hook in
`want_level`, `descriptor/host.rs` `from_base` with the copy's level count, and the hooks
in `draw.rs` `heap_textures` (`SMALL_PER_PASS`, `GROW_PER_PASS`, `GROW_KEEP_FREE`). The
commit's own diff was not readable here. Licence: GPL-3.0-or-later (that repository's
LICENSE is the GNU GPL version 3).

**The real default.** The code's default is on, in the fork and here, but only while
`resource::held_only()` holds: `VICTORY_HELD_LEVELS` not `0` and levels on demand off
(`!tiles::wanted()`). With `VICTORY_LEVELS_ON_DEMAND=auto` on a card of 8 GiB or less, or
`1`, textures are made level by level another way and this stays off: that is the "switch
off" the fork's counter said. The fork's own `victory play` sets `VICTORY_LEVELS_ON_DEMAND=0`
and then it is on; the logs the project kept say the same: of the fork's runs under
`bench/experiments/E2/logs`, those that set `auto` count "switch off" 1.6 to 1.9 million
times and make none; the one with `0` (`latest-3.log`) made 29,199 small, all grown since,
and turned 27,930 down because the card was past 97 %. This tree's `victory play` sets `0` too,
so it is on there as in the fork. `--set VICTORY_SMALL_WHEN_FULL=0` turns it off.

**The same as the original.** The switch, `VICTORY_SMALL_COPY_KB`, the 512 textures a pass
makes small at most, the 97 hundredths of the budget (less the free parts of the texture
blocks) the card may reach with small copies, the texture whose copy exists already being
shown from it and marked small if it holds fewer levels than its views ask for, the rule
that a copy marked small is not replaced by a view's `want_level` before it grows, and the
view's levels cut to those the copy has.

**Different here.**

- A texture the card copies (`want_whole`, `Hosted::whole`) is never made small and a copy
  marked small that the card then copies gives the mark up (it must hold every level).
- Refused textures are told by `Hosted::refused` (the fork has `creation`); growing replaces a
  copy with `resource::replace`, as `want_level` does.
- The fork's other uses of the pass (its first-upload allowance, face headroom) do not exist
  in this tree; the small copy is made where the slot would have been held back
  (`WithoutRoom::Hold`).
- With `VICTORY_POOL_GATE` a small copy is cut from a free piece of a block if one fits, and
  if it needs a new block the gate may hold it back like any other (the slot then waits
  with its mark, and grows without having had a copy). `grow_small` runs while the gate would
  let a block be made (or the blocks hold much free space).
- Counters (log line `textures made from their small levels for want of room`, every five
  seconds): made small, grown, gone before they grew, waiting to grow, and the reasons a texture
  was not made small (switch off, not filled by the title, not placed, alias, the card copies it,
  refused, no smaller level, the pass's count, the card past 97 %, no texture view), those shown
  from a copy they had, and those made whole because they have no smaller level.
- Tests: `cargo test -p scarturtlett-gpu --lib resource::tests::a_small_copy`,
  `resource::tests::small_copies`, `descriptor::host::tests::views_count`.

## Asked again after `E_OUTOFMEMORY`: uploads, staging, pipelines, textures

**What.** Four places where a refusal for want of memory (`0x8007000E`) ended a thing
for good and now ends it only if asking again fails:

- *Upload buffers* (`host.rs` `Host::upload_buffer`, `try_upload_buffer`,
  `make_or_free_and_retry`): refused, asked once more after every spare no list holds
  was freed (`host::free_spares`: the spare scratch chunks and the empty blocks of
  staging, `pool::free_staging_spares`).
- *Staging blocks* (`pool.rs` `staging`, `StagingGrowth`): a 64 MiB block the host
  refuses is made at 32, then 16 MiB, then at what the piece needs (rounded to 64 KiB
  and to a power of two); that size is asked for first for 500 ms. A block now knows its
  own bytes (`Memory`, `Block::usable`).
- *Pipelines* (`pipeline/make.rs` `Pending::make`, `pipeline/host.rs` `note_oom`,
  `take_oom`): a host pipeline (or its root signature) refused for want of memory is
  asked three more times (after 50, 100 and 200 ms, the spares freed first) before
  the pipeline is left without a host pipeline for the run. A pipeline refused for
  want of memory is no longer made once more without its rectangle geometry stage
  (it would have kept that for the run).
- *Textures* (`resource.rs` `hosted`, `host_texture_made`, `Hosted::pressured`,
  `oom_refused`; `draw.rs` `heap_textures`): a host copy turned down for want of
  memory is no longer "refused for the run" (`Hosted::refused`): its slot is held
  back and asked again (not before the cooldown `residency::upload_refused` keeps
  after such a refusal ends).

No switch, as in the original: they only act where the host already said no.

**From.** github.com/trustno1-coder/VIctory-NVIDIA at `f5c3d243`, read in the checkout
(`bench/fork-work/nvidia-latest`): `host.rs` `make_or_free_and_retry`,
`try_upload_buffer_own`, `free_all_spares`; `pool.rs` `StagingGrowth`; `pipeline/make.rs`,
`pipeline/host.rs` and `pipeline/refused.rs` (retryable pipelines); `resource.rs`
`CREATION_PRESSURED`, `TextureDeferred`. The commits, as the project's notes name them
(`bench/research/commit-mining-nvidia.md`, 1a-1c): `da27f2ca` (#1472, staging retried with
smaller blocks), `c3667874` and `e8ae5df3` (#2349, #2347, pending uploads retried after
E_OUTOFMEMORY), `64818e37`, `0224c277`, `eb2b947c` (#2578, #2616, pipelines refused for
OOM retried). Their diffs were not readable here. Licence: GPL-3.0-or-later (the
repository's LICENSE is the GNU GPL version 3).

**The same as the original.** Upload buffers asked once more after the spares are freed
(and not asked again when nothing was freed); staging's 64, 32, 16 MiB, then the
request's size, one try to each, only for `E_OUTOFMEMORY`, with the 500 ms backoff on the
size that was made; three tries for a pipeline.

**Different here.**

- The fork's pipeline retry sits in its refusal book (`refused.rs`, with a compile-memory
  estimator, `VICTORY_COMPILE_MEMORY`, which this tree has not): here it is a loop in the
  worker that makes the pipeline, which waits on the thread that asks for it at most 350 ms.
- The fork frees its upload spares (`UPLOAD_SPARE`) too; this tree has none besides the
  scratch chunks and staging's empty blocks.
- The texture hold uses this tree's cooldown (`residency::upload_refused`, 500 ms after an
  `allocation_error`) where the fork keeps a state per texture (`CREATION_PRESSURED`)
  and a deferral error (`TextureDeferred`).
- Not ported: the compile-memory estimator and admission (`VICTORY_COMPILE_MEMORY`,
  `64818e37`), `da27f2ca`'s other half (the fork's spare budgets under host pressure).
- Counters (log line `asked again after E_OUTOFMEMORY`, every five seconds): upload buffers
  made once the spares were freed (and refused again), staging blocks made smaller and the
  MB less, pipelines asked again, made on a later try and refused after the last, textures
  turned down and not given up and made afterwards.
- Tests: `cargo test -p scarturtlett-gpu --lib host::oom_tests pool::staging pool::a_block_made_smaller
  pipeline::make::tests::a_pipeline_refused`.

## Window mirror: each title page of the windows held once (`VICTORY_WINDOW_MIRROR`)

**What.** The switch `VICTORY_WINDOW_MIRROR=1` (unset or anything else: off, and
the code path is the one there was). A window of title memory outside buffers
that would be a host copy of its own in the PC's memory is instead a view into a
mirror of the title's addresses: one reserved buffer for each 4 GiB of them,
whose 64 KiB tiles are mapped, as windows ask for them, to pages of 16 MiB heaps
of ours in the PC's memory, which the CPU fills through a buffer placed over
each heap. A title page has one page in the mirror however many windows show it
(the 256 KiB grid, the tails, the reach past a cell), and a title address has
one GPU address while its page is mapped. Where: `crates/victory-gpu/src/window_mirror.rs`
(new), and in `shadow.rs` (`Shadow::mirrored`, `ptr`, `room`, `runs`, `loose`,
`copy`, `update`, `let_go_idle`, `mirror_let_go`), `procmem.rs` (the mirror's
counts in the `shared memory:` line), `watch.rs` (`title_memory_freed` calls
`mirror_let_go`) and `lib.rs`.

**From.** github.com/Cyber-Croissant/Victoire-NVIDIA, the commits `5508e9a`
("window mirror") and `887a494` (its follow-up), as `crates/victory-gpu/src/mirror.rs`
and its hooks in `shadow.rs` of the checkout the project keeps for study
(`bench/research/clones/Victoire-NVIDIA`; the project's notes are
`bench/research/commit-mining-others.md`, item 2). That repository's `LICENSE` is the
GNU General Public License, version 3 (29 June 2007), and its manifest says
GPL-3.0-or-later, the licence of this tree. The commits themselves could not be
shown in the session that made the port (`git -C` into the clone was refused by
the tool), so the file was read as it stands in the checkout's working tree: a
later change to `mirror.rs` there would be in it. The design (a reserved buffer
per 4 GiB, heaps, pages shared by title address, 30 seconds before a page nobody
holds is unmapped), the page arithmetic and the names `REGION`, `PAGE`,
`View::at`, `View::bias` are the fork's; the tests and the lines are ours. Not
ported: `VICTORY_CARD_LEAN` (`ca88aa1`, `6ebf5f2`, `7e943e7`, `8840598`: card copies
with no CPU side), the adaptive window reach (`2a62a9d`), and the mirror's census line
in the fork's `xmem.rs` (this tree's `procmem.rs` says it). (`VICTORY_CARD_LEAN` is ported
since: see "Lean copies in the card's memory" below.)

**Same as the fork.** The switch, the 4 GiB regions (tiles past 4 GiB of one reserved
buffer read zeros on its card), the heaps (custom, write-back, pool L0; the fork's
are 64 MiB, ours 16), the windows being views (`Shadow::buffer` is the region's buffer, `offset` counts
from its start), the 30 seconds a page nobody holds stays mapped, the tile mappings
made on the host's queue, a window that crosses a region's end staying a copy.

**Different here.**

- The module is `window_mirror` and not `mirror` (the NVIDIA lineage has a
  `mirror.rs` of another kind; this tree has none now).
- Shaders writing a window work. The fork gave the window's `data` as title memory
  itself, so a range its shaders were declared to write was compared with its own
  snapshot and nothing went back. Here the copy's bytes are reached through
  `Shadow::ptr`, page by page, in every place that read or wrote `data`: the
  snapshot (`writing`), the compare (`differing`, `find_all`), the copy-back,
  the relay's merges (`relay_merge`, `land_back`) and the title's bytes put in under
  shader writes (`merge_page_under_writes`). The pieces those cut (64 KiB of title
  memory) are the mirror's pages, so no piece is split. Windows over the same pages
  would let one's refresh write title bytes over what another's shaders write: the
  pages of a range declared written are noted (`View::writing`,
  `View::others_writing`) and `Shadow::update` leaves them alone until the
  copy-back is done. (A test fails without it.) In the logs of this tree's route no
  window outside buffers was ever compared (0 ranges, 11 runs), so this is for the
  runs that are not these.
- Needs tiled resources of tier 2 (a tile with no memory reads zeros there, and
  windows are read past their ends; at tier 1 it is undefined): below it the windows
  stay copies, counted. The same for a window across a region's end, a region or a
  heap the card refuses, and no host. The reasons are counted
  (`window_mirror::Fallback`) and said in the lines.
- A window that would lie in the card's own memory (`window_card_for`), in place
  (`inplace::place_for`) or in mapped card memory (`VICTORY_WINDOWS_BAR_MB`) is
  that, as before; the mirror takes what would have been a copy in the PC's memory.
- New heaps are waited for as `shared_buffer`'s are (`not_resident`, `resident`,
  `mapped`), the buffers placed over them are counted by `procmem::tracked`
  (`Held::Mirror`), and a heap all of whose pages are free goes back through `retire`
  (the fork never gave one back; how soon, and which free page a new page takes, is
  in "Heaps close to the pages" below).
- A window's pages and the host copies are counted apart: a view is not in
  `live_copies` ("host copies of title memory" falls by what the mirror serves), the
  heaps are in the `shared memory:` line (heaps, windows alive, pages mapped and
  shared by more than one window, what separate copies would have held, tiles
  mapped and unmapped, windows made as copies by reason) and in the process line's
  named bytes. `window_mirror::line` (every five seconds, from `shadow::exact_line`)
  gives the windows served, tiles mapped and unmapped and the calls made per frame,
  the bytes saved against separate copies and the fallbacks.
- When the title frees memory (`title_memory_freed`) the windows over it are let go
  (`shadow::mirror_let_go`), so that their pages go idle at once. Memory the runtime
  maps anew is not: the write watch notes it, and the next refresh copies it into
  the pages as into any copy.
- Tests: the page arithmetic, the table (sharing, release, idle, sweep, heap
  trimming, writes), the run coalescing and the policy without a device; windows
  over fake heaps for what is read, copied, snapshotted, compared, put back and
  left alone; one ignored test on the software adapter with the debug layer
  (`cargo test -p scarturtlett-gpu window_mirror -- --ignored --nocapture`: heaps of 16
  pages, regions of 64 MiB, 8.4 MiB of commit; 0 messages of error; the card's reads
  through shared pages, of a page given back and of a page taken again checked).
  The software adapter refused a reserved buffer of 4 GiB (`E_OUTOFMEMORY`), which
  is why that test uses regions of 64 MiB there; `VICTORY_MIRROR_TEST_CARD=1` runs
  the same test on the default adapter, with the debug layer and the real 4 GiB
  region, to learn before a run of the title whether the card makes one (not run
  here: nothing of ours touches the card while the title may be running).

### Heaps close to the pages (compaction, 2026-12-01)

**Why.** In a real run (100 s in the scene) the mirror held 170 heaps (2,720 MB) for
27,740 pages mapped (1,733 MB): 987 MB (36 %) of the heaps were free pages, and 2,908
pages (182 MB) were held by no window. With the mirror on the host copies fell to
770 MB, so the total (3,490 MB) was 320 MB above the 3,168 MB of separate copies.

**Cause.** The slots that were free were not in a few heaps but in all of them, and no
heap was ever empty: a heap goes back only when every page in it is free, and a page
stays in its slot for as long as its window lives, so a few pages that live long (the
windows of what the title keeps) pinned each heap that the loading and the freeing of
the scene had filled and emptied around them. Neither the lowest-first order of free
slots nor the 60 seconds before an empty heap went back was the cause: on a model of
the run (the tests below: 17,000 windows made, about 4,200 alive at the end, 10,000 of
them made in the first 15 seconds and most freed by the title between the 25th and the
60th second) the old policy ends with 156 heaps for 26,500 pages (33.6 % unused; the
run measured 36 %), and giving the fullest heap's free page first and giving empty
heaps back at the next sweep changes the number by nothing (33.6 % too: all those
heaps hold a live page). Heaps are shared by all regions and windows, and nothing is
reserved ahead beyond the last heap's unused pages. Smaller heaps do not help the old
policy (4 MiB heaps: 36.8 % unused in the model, 16 MiB: 36.9 %): the pinning pages are
as many.

**What changed** (`window_mirror.rs`, `host.rs` for `at_rest`, `procmem.rs` for the line):

- A new page takes a free page of the fullest heap that has one (`Table::take`), so
  sparse heaps are filled last and only lose pages. (No change alone, but it keeps what
  compaction empties empty.)
- Compaction (`Table::compact`, `Mirror::compact`): in the sweep, while the free pages
  of heaps that are not empty are a heap's and the reserve or more (`wants_compaction`;
  the reserve is a heap or a fiftieth of the pages mapped, `Table::reserve`), pages of
  the sparsest heap whose pages can all be moved are copied (64 KiB, by the CPU) into
  the free pages of the fullest other heaps, their cells (`Page::cell`, the CPU address
  that the views of the page share: `View::at` reads it) are set, and their tiles are
  mapped to the new page by `UpdateTileMappings` on the host's queue, one call per run
  and heap. The GPU address of a title page does not change. At most 512 pages and 5 ms
  a sweep, 32 pages at a time with the mirror's lock let go between (a window being
  made on another thread waits a few hundred microseconds at most). Pages that shaders
  may be writing (`writers > 0`) are not moved; a heap that has one is not emptied.
  Idle pages (held by no window) are moved like the others.
- Only at rest: `crate::host::at_rest()` is true while the throttled `host::sweep` runs
  (its caller waits for a moment with nothing in the air: the submission that is about
  to start is not counted yet, and with `late` flights are landed first) and no
  submission is between started and finished. In `sweep_now` made to make room while a
  list closes it is false and nothing moves (counted as "put off"). That is the rule
  the tree already uses for letting go of what lists may name; nothing reads the old
  slot on the card (no list runs), nothing reads or writes the pages by the CPU (the
  submitting thread is here, and the landing threads are done), and a list made after
  finds the new mapping because the mapping calls come first on the same queue.
- Empty heaps go back at the next sweep (1 second and 4 frames, `TRIM_MS`; it was 60
  seconds), keeping the reserve of free pages; the "lowest heap stays" rule is
  replaced by the reserve. `D3d::give_back` still goes through `host::retire` (after
  the submissions that may have read it, and `bury_lag` more): a heap dropped while
  tile mappings away from it were still queued took the test process down (exit
  code 2173, no message) until the test waited for the card first.
- The 30 seconds a page held by no window stays mapped (`KEEP_MS`) are kept, because a
  descriptor slot made earlier may still show its GPU address, and the mirror cannot
  see that: the buffer is the region's, shared by all windows, so `references` of the
  buffer, which lets go of a copy only when no slot holds it, says nothing here. Unmapped
  too early such a slot reads zeros (tier 2) where it read the title's bytes. What
  changed is that those pages no longer pin their heap: they are moved like the others.
  A shorter time is a risk to take only with a way to know a slot's address (not done).
- The census says, in the `shared memory:` line and the five-second mirror line: heaps
  and their MB, MB mapped, MB and percent unused, pages held by none (and MB), tiles
  moved by compaction in all and per second with the ms they took and the mapping
  calls, sweeps put off (not at rest) and sweeps that stopped at their pages or time
  with more to move, heaps given back (in the interval and in all).

**Model** (`cargo test -p scarturtlett-gpu window_mirror -- --nocapture`, tests `the_run_*`
and `heaps_*`): % of the heaps' pages with no title page, from the 45th second to the
95th, every 5 seconds.

| 16 MiB heaps | 45 | 50 | 55 | 60 | 65 | 70 | 75 | 80 | 85 | 90 | 95 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| before | 0.5 | 0.3 | 1.0 | 3.7 | 7.3 | 11.9 | 16.4 | 22.0 | 28.8 | 36.9 | 35.1 |
| compaction, 512 a sweep | 0.5 | 0.3 | 1.0 | 2.4 | 3.0 | 3.3 | 3.4 | 3.4 | 5.1 | 5.3 | 0.7 |
| compaction, 256 a sweep | 0.5 | 0.3 | 1.0 | 2.4 | 3.6 | 4.6 | 4.9 | 6.4 | 9.0 | 13.6 | 4.5 |

The run ends with 26,624 pages of heaps for 26,512 mapped (0.7 %); the mean of the last
20 seconds is 3.2 % and the worst 5.7 %, while the title's wave of frees comes in (the
pages of the windows let go are held 30 seconds, and a heap comes back as soon as it
is moved out). 10,620 pages were moved in the run (about 660 MB of copying), at most 512
in a second. With 4 MiB heaps: ends 0.5 %, last 20
seconds mean 2.6 % and worst 4.6 %: smaller heaps only move the slack, a point or so,
for four times the heaps (each a `CreateHeap`, a wait for residency and a buffer), so
the heaps stay 16 MiB.

**Tests.** Table (the fullest heap first, heaps made only when needed, the reserve,
which pages move and where, shaders' pages left alone, the budget, nothing moves while
the free pages are in empty heaps, the table's invariants after every step), the mirror
over fake heaps (a moved page's bytes, its views and its tile; a sweep that may not move
pages; batches and the time), the model above, the lines' text, and the ignored test on
the software adapter with the debug layer (now also: 48 pages in three heaps, 37 let
go, the last page moved into the first heap, the card reads the pages that are left
at the same addresses and zeros where pages were let go, the empty heap given back;
10.3 MiB of commit, 0 messages of error).

**To read in the next run** (`shared memory:` line and `window mirror (...) per frame`
line): heaps MB close to mapped MB (about 1.8 GB for 1,733 MB mapped: success is
"unused" under 5 %, and "host copies of title memory" plus the heaps under the
3,168 MB of separate copies by 600 MB); "moved by compaction" a few hundred pages a
second at most while pages are being let go, and its ms (the copies cost about 5
microseconds a page over plain memory in a debug build, plus the mapping calls: 512
pages should take 3 to 5 ms, and 5 ms is the cap, so a rate that stays under 500 a
second with "out of pages or time" climbing means the time is limiting); "sweeps put
off" 0 or few (a count that climbs means `at_rest` is rarely true and compaction does
not run); "sweeps out of pages or time" 0 once the heaps have caught up (it is not a
defect while the title is letting go of much at once); heaps given back more than
before. Frame time as before.

**Risk of what is seen.** A moved page is copied whole before its tile is mapped to the
copy, and a list that runs after finds the new mapping, so what the card reads is what
it read. What could show: (a) a page moved that shaders were writing: the pages
declared written (`writers`) are not moved, and nothing runs at the sweep; (b) a
thread writing a page by the CPU at the moment it is moved (the write would be lost): the
sweep is on the submitting thread before the submission, and the relay's landing threads
are done (`flying()` false); a window made on another thread only holds pages and takes
the mirror's lock; (c) a host that is not at rest: nothing is moved then. A lost write
would show as stale bytes in that page of a window until it is copied from title memory
again. (Not run on the card by this session: the real GPU path is the one the software
adapter ran, with its debug layer.)

### Views at a region's end (device removal, 2026-12-01)

**What happened.** With `VICTORY_WINDOW_MIRROR=1` the device was removed in about one run
in three, during loading, after the layer said five times that a shader view of a region's
buffer was invalid ("FirstElement (1072966124) ... NumElements (value = 775700) must be
between 1 and 775700"). The view did not run past the buffer: each of the five ended
exactly at the buffer's end (first + count = 2^30 dwords), suffixes of one title buffer
that ends where a 4 GiB line does.

**Cause** (measured on the card with the debug layer, `VICTORY_MIRROR_TEST_CARD=1`, one
device per case): on a reserved buffer of 4 GiB a shader resource view that ends in the
buffer's last eight elements is refused, and the layer removes the device, whatever its
start, length and format (raw and 32-bit typed: the last 32 bytes; bytes: 8; 16-bit: 16;
16-byte elements, typed or structured: 128; structured of 64 bytes: 512). Views that end
eight elements before the end are taken, and so are unordered access views, constant
buffer views, vertex and index buffer views to the very end, and shader views to the end
of a 3 GiB buffer (so it is a 32-bit count of the runtime's, not a bound check). A copy
is never 4 GiB, so no view of one ended there; a window that ends where its region does
is a view of exactly that buffer, and the views the code makes over a window reach its
end by construction (root SRV tables, raw twins, the title's own suffix views).

**What changed.**

- A window that reaches the region's last tile stays a copy of its own
  (`window_mirror::at_the_edge`, `Fallback::Edge`, counted and said in both lines): 64 KiB
  is more than eight elements of the largest stride the host takes (2048 bytes) and more
  than a constant buffer view rounded up to 256.
- A buffer view over a window of the mirror shows the window's own bytes only
  (`Shadow::extent`, `window_mirror::within`), as a copy's view shows its copy only: a
  view before the window's start or past its end is refused (left null) as it was for a
  copy. Before, the mirror accepted views up to the region buffer's end, 4 GiB. The raw
  twin is cut at the window's end too (`twin_reach`). Counted by reason (`Refusal`).
- No shader view is made that the card cannot size (`window_mirror::srv_limit`, used by
  `buffer_view_ok`, `raw_view_range` and the twin): it is left null and counted
  (`Refusal::Wraps`), with one warning, instead of calling the device. A constant buffer
  view over a window that would end past the region's buffer is left null the same way.
- `memory.rs` made the raw view of each numbered copy from byte 0 of the copy's buffer: for
  a view into the mirror that is the start of the region's buffer, not the window
  (a view that starts before the window). It starts at the window's offset now.
- Not changed, and checked: vertex and index buffer views are cut at the window's end
  (`left`); root descriptors are GPU addresses with no size; unordered access views set no
  counter (`CounterOffsetInBytes` 0, no counter resource) over windows.

**Tests.** `a_window_that_reaches_a_regions_last_tile_is_not_mirrored`,
`a_shader_view_of_a_regions_buffer_stays_inside_the_window_and_below_what_the_card_sizes`
(the five views of the evidence), `a_shader_view_that_ends_in_the_last_8_elements_of_a_4_gib_buffer_is_refused`
(`buffer_view_ok` with the evidence's numbers: it took them before), the line test, and the
ignored test on the card that states the rule for eight kinds of element
(`VICTORY_MIRROR_TEST_CARD=1 cargo test -p scarturtlett-gpu on_the_card_a_shader_view -- --ignored --nocapture`).
The software adapter has no room for a reserved buffer of 4 GiB, so the rule is only
measured on the card; the ignored test of the software adapter now also takes a window
next to the edge and checks the layer's messages (0).

**To read in the next run** (`window mirror (...) per frame` line, at its end): "in a
region's last tile" is the windows made as copies for this (expect a few at most, 0 in
most runs); "buffer views over windows left null" before the window's start / past its
end / ending in the last 8 elements of 4 GiB: the last must stay 0 (a window never
reaches the edge, so it would mean a view that is longer than its window and ends at the
region's end); the first two count views that a copy would have refused too. No
`Dimensions of the View are invalid` lines from the layer, no device removal.

## Lean copies in the card's memory: no CPU side until shaders write them (`VICTORY_CARD_LEAN`)

**What.** `VICTORY_CARD_LEAN=1` (unset or anything else: off, and the code path is the one
there was; the default is for the maintainer to set after measuring). A copy of a title buffer
that lives in the card's memory (`shadow::cards`) has two sides: the card's, which shaders
see, and the CPU's, in pinned memory of the PC's as big as the copy, which takes title
memory at each refresh and is the reference of everything that finds what shaders wrote.
For a copy no shader writes the CPU's side is a stop on the way (title memory, CPU side,
send ring, card) that nothing is compared with. A lean copy has none: its bytes are title
memory's, a refresh only notes the range, and the send ring reads title memory when the
submission is taken. Where: `crates/victory-gpu/src/card_lean.rs` (new), and in `shadow.rs`
(`Card::staging` set once, `Shadow::data` an atomic pointer, `Shadow::is_lean`, `unlean`,
`copy`, `lookup`, `card_make_before`, `gpu_writes`, `keep_stores`, the landing functions),
`host/send.rs` (`take`), `host.rs` (`card_before`, `send_own`), `host/upcheck.rs`,
`procmem.rs` (the `shared memory:` line) and `lib.rs`.

**From.** github.com/Cyber-Croissant/Victoire-NVIDIA, the commits `ca88aa1` (the feature),
`6ebf5f2` (title reads on several threads, ranges up to 16 KiB apart joined), `7e943e7`
(reads spread over the threads in batches of up to 512 KiB or 64 stretches) and `8840598`
(the fork's play default), read as the diffs the project keeps
(`bench/research/victoire-*-card-lean.diff`; the clone itself could not be read from the
session that made the port). That repository's `LICENSE` is the GNU General Public License,
version 3, and its manifest says GPL-3.0-or-later, the licence of this tree. The idea, the
switch name, the rule below, the 16 KiB gap and the 1 MiB pieces and 512 KiB / 64-stretch
batches are the fork's; the code was written again for this tree's `shadow.rs` (which has
the window mirror, the relay and no `before_lock`), the tests, the counters and the lines
are ours.

**The rule: when a lean copy needs a CPU side.** The CPU's side is made, once, for good,
filled from title memory, by the first of (`card_lean::Reason`):

1. shaders are declared to write the copy (`Shadow::gpu_writes`; not in write-combined
   memory that `VICTORY_WC_NO_BACK` leaves on the card: its writes are never read back);
2. shaders store in it what is not declared (`Shadow::keep_stores`: only dwords the title
   changed go up, and that compares with the CPU's side);
3. a submission is to compare it with what its shaders wrote, or to look at it
   (`Shadow::card_make_before`, the first look at declared and looked-at ranges, when the
   card's hashes of its pieces are made; the CPU's side is the reference of the merge);
4. the send ring has no memory and the ranges go up as copy commands from a CPU side
   (`Host::card_before`; the fork lost those ranges).

What finds or lands shader writes (the compare and fetch, `card_merge`, the relay's
`card_merge_relay` and `land_card`, the title's bytes put in under flights'
writes) only runs for copies with the hashes, made by (3), or for ranges declared by (1).
Shaders write a copy only in ranges declared before the submission, and the declaration
(at recording) and the making of the hashes (in `card_before`) both come before the
submission's lists on the queue. So no shader writes a lean copy while it has no side, and
a title read of memory shaders wrote cannot be missed: the title reads title memory, which
only the copy-back writes, and the copy-back needs the side. A write that nobody declared
is not found with a side either (as before). What is not a reason: a refresh, a title
buffer copy done on the CPU (`send_copied`), the title buffer copy at its place in a list
(`place_copy`: it declares the destination, so (1) applies; for a copy in write-combined
memory `placed_copy` finds title memory holding the bytes already).

**Same as the fork.** The switch and what it rests on (`VICTORY_SEND_OWN` on, no
`VICTORY_SEND_CHANGED`, no `VICTORY_UPCOPY_CHECK`, no copy timings of a diagnostics
build; else it is off, said once in the log); only title buffers' copies are lean
(windows on the card, `by_address` copies and write-combined copies are not);
`Card::staging` unset until given; `data` is title memory itself until then; the three
reasons; the send ring reading lean ranges out of title memory by stretches (ranges up to
16 KiB apart are one), in jobs of at most 1 MiB, in batches of up to 512 KiB or 64 jobs
on `land::each_under`'s threads.

**Different here.**

- *Fill before show, under a lock.* The fork stored the data pointer and the staging
  buffer and then filled the side, so a send that saw a side saw it half filled, and a
  range a refresh noted while the side was being filled was sent from a side that was read
  before it. Here the fill is made first, under `Card::side` (a lock that refreshes of a
  lean copy take shared, `Shadow::copy`), and the pointer and the buffer are shown after.
  A test fails with the fork's order (`nobody_sees_the_side_before_it_is_filled`).
- *A side that cannot be made.* The fork warned and went on with title memory as the CPU's
  side (the compare would have written the card's bytes into title memory through a plain
  pointer). Here the copy stays lean, asks again at the next call, and everything that
  lands shader writes returns at once for it (`card_merge`, `card_merge_relay`,
  `land_card`, `merge_under_writes` says "settle the flights", `take` copies instead of
  comparing); counted (`CPU sides that could not be made`) and said in a warning.
- *The send ring without memory* gives the copy its side (reason 4) or, if the PC has no
  memory for that either, puts the ranges back to be sent (`Shadow::resend`).
- *One compact buffer.* The fork read a lean copy's ranges into a buffer from its first
  range to its last (up to the copy's size, uninitialised). Here the stretches of all lean
  copies of a take lie one after another in one buffer (`card_lean::Reads`), so a copy
  with ranges at both ends costs the bytes read.
- *The title address, not the data pointer*, is where lean ranges are read from: a copy
  given its side meanwhile is read from title memory all the same.
- *Counters.* A lean copy is not counted with the host copies until it is given a side
  (`shadow::live_copies`, which the `process memory:` and `shared memory:` lines say), and
  buffers in system memory (`procmem::Held::Shared`) are made only for sides, so "host
  copies of title memory" and "buffers in system memory" stay what the PC holds. The
  `shared memory:` line adds, inside "buffers in system memory": CPU sides of copies in the
  card's memory (count, MB) and lean copies without one (count, MB not made).
- *The line* (`card_lean::line`, every five seconds with the mirror's line): per frame, MB
  of title memory read for lean copies' sends, kernel copies, batches, ms, submissions
  that read, MB of refreshes noted without a copy; now, lean copies alive and MB of CPU
  sides not made, copies with a side; since the start, lean copies made, given a side
  later by reason, sides that could not be made. (The fork's census line counted copies
  made lean and given a side; this tree has no such census.)
- Not ported: the fork's `card_census` array and its `xmem.rs` text (this tree has none),
  `play`'s default (`("VICTORY_CARD_LEAN", "1")` in `apps/victory/src/play.rs`) and the
  line in the fork's launcher script: the default is the maintainer's to set after a run.

**Tests.** `cargo test -p scarturtlett-gpu --lib card_lean lean_tests procmem`: the switch and
what it rests on, the stretches (gap, order, place of every byte, the jobs read exactly the
stretches), batches, the counters and the line; a lean copy has title memory for its
bytes, a refresh only notes (and counts) the range, the side is made once and filled, a
refresh after it copies into it, no memory leaves the copy lean and asks again, a compare
gives the side first and without one makes no hashes, what lands shader writes does
nothing for a copy without a side, the title buffer copy at its place writes nothing, and
the side is never seen half filled; the `shared memory:` line. Not run without the card:
the real send ring (`host::send::take` reads through the kernel into one buffer: the
pairs and runs are the same code as before, with a different base address).

**To set and read in the first run.** `--set VICTORY_CARD_LEAN=1` (with `VICTORY_SEND_OWN`
at its default). Read: `shared memory:`: "CPU sides of copies in the card's memory" falls
by the MB the lean copies did not make (the fork: 1.31 GB of sides to 0.81, about 0.5 GB
of process RAM, 0.6 GB of the sides being those of copies no shader writes), and "host
copies of title memory" by the same; the lean line: "given a CPU side later" should be a
few dozen at the start of a scene and then stop (a count that keeps climbing is copies that
are first written late, and each makes its side, filled from title memory, on the thread
that records the list, so a frame hitch), "could not be made" 0, MB read per frame and its
ms (the fork: sends taken 1.7 ms to 2.8 ms a frame) against the line "bytes of submissions'
own sent up per frame" (its ms includes these reads). The visual risks are the ones of a
copy that shaders write and that was lean until then: stale or exploded geometry and
skinning in the frame a copy gets its side, or after it (a compare that takes a title
byte for a shader's: bytes put into title memory that are older than the title's), and
anything the title reads that shaders wrote (it reads title memory: nothing of the copy-back
changed for copies with a side).

## Allocator trim (`VICTORY_ALLOCATOR_TRIM`)

**What.** A D3D12 command allocator never gives back the most its list ever recorded, and
making one with its list costs the driver about a megabyte of the process's private bytes
at once. A measured run of this tree (diagnostics build, 60 s into the scene, RTX 3050 6 GB,
32 GB RAM) had 1,513 host lists alive, 1,040 preludes made for them and 5,012 MB of private
bytes grown while lists were made, of ~14.6 GB of private memory at host addresses of which
the layer could name ~3 GB. With `VICTORY_ALLOCATOR_TRIM=1` a host list's reset (and a
prelude's, before it records again) takes a new allocator when the one it has is
`VICTORY_ALLOCATOR_TRIM_S` seconds old (default 30, 5 to 3600) and recorded much; idle host
lists nobody took for that long are let go, and so are the scratch chunks kept all of ten
seconds and never taken. Unset or `0`: off, as before (the default for now; `victory play` does
not set it: `--set VICTORY_ALLOCATOR_TRIM=1`).

**From.** github.com/trustno1-coder/VIctory-NVIDIA, the working tree at `f5c3d243`
(`bench/fork-work/nvidia-latest`), which is GPL-3.0-or-later as its origin states; its header
credits the memory stack by skornuta, `skornuta/victory-memory-stack` at `57fb136`, which
it states as GPL-3.0, patches 13 and 17 (recorded as written there: the stack's own licence
text was not read, and the two statements are kept apart). In the fork: `crates/victory-gpu/src/host.rs`
(`allocator_trim`, `ALLOCATOR_TRIMS`, `allocator_refresh`, `Spare::trim`, the ten-second trim in
`give_chunks`, and the two calls: the reset of a host list and the recording of a prelude),
`crates/victory-gpu/src/list.rs` (`idle_trim`, `stale`, the trim in `recycle`) and
`apps/victory/src/play.rs` (the default, which this tree does not take). The code was read
and written again for this tree's lineage (host lists in a pool of idle ones, thin
recordings' back lists, no prelude pool, `retire` with a lag), not copied.

**The same as the fork.** The two switches and their meaning (`1` only; seconds not a number
are 30, kept within 5 and 3600); a swap only inside a reset (a list's reset and a prelude's
recording, where its last submission has finished), never at a close or a submission; the
old allocator goes through `retire`; idle host lists older than the seconds are destroyed,
oldest first (the pool is last in, first out); the spare scratch chunks' low-water mark
over ten seconds (`Spare::low`): what was kept the whole window and never taken goes,
oldest first; the first trim has no window and takes nothing.

**Different here (ours).**

- The size rule: an allocator is replaced only if the cycles since it was made recorded at
  least `trim::SMALL` (256) title calls into the host list in one cycle (entries of the
  plan, for a prelude). Below that, `Reset` is all: a new allocator costs as much to make as the
  old one holds. A guess, not a measurement: the counters "kept as they recorded little"
  and "taken anew" say whether it is too high or too low. An old small allocator is not made
  young, so the first big cycle swaps it.
- A new allocator that the device would not make leaves the old one in use and is asked for
  again after the same seconds (counted).
- Idle host lists let go are retired (`host::retire`), not dropped on the spot, though each was
  reset after its flight landed. They are also let go once a second from the sweep, not only
  when `recycle` puts one away (nothing is put away while the title makes no submissions), and
  the warm few (`trim::WARM`, 32) never go by age, so a pause does not leave the next frame to
  make hundreds.
- Thin recordings' back lists (`list/thin.rs` `BACKS`: a leaked `List` each, holding a host list,
  never freed, as many as recordings were ever live at once) are let go the same way
  (age, warm floor, once a second). A back list holds a host list no submission took (a
  submission takes the host list away and leaves a new one), so it is dropped at once, and a wait
  recorded in it and never submitted is forgotten with it (`forget_waits`).
- `HostList::allocator` is a `Mutex` (locked only by the reset); the prelude is a
  `Mutex<Option<..>>` in place of a `OnceLock`.
- Not ported: the fork's prelude pool (`VICTORY_PRELUDE_POOL`: a prelude held only while its
  list's submission runs), `Spare::trim_above` with its floor for memory pressure, and the
  uav spare pool's window trim (this tree has neither pool).
- The safety rule for releasing an allocator, in the doc comment of `host/trim.rs`: replaced only
  inside a reset after the list's last submission finished, and through `retire` (dropped once
  every submission started or queued by then has finished, and the bury lag after), so the
  commands of a list that may still run are never in a freed allocator.

**Also here (procmem, every build).** The `process memory:` line says `host lists alive N`
and `window mirror heaps`, and "named" no longer adds the title's mapped views (sections of
physical pages: not private bytes) to what explains the private bytes. The upload buffers
(all of `Held::Upload`) are named: measured with a real device, an upload buffer of 128 MB
grew the process's private bytes by 128 MB (`an_upload_buffer_is_in_the_private_bytes`); the
line also says what unnamed would be without them.

**Counters** (`host/trim.rs`, one line every five seconds, `host lists alive ...`): host lists alive
and where the pools keep some (idle pool, thin back lists, the rest: in the air, landed or held
by title lists), allocators taken anew since the start (lists, preludes) and per second over
the last interval, old allocators kept as they recorded little, idle host lists let go (pool,
back lists), spare scratch chunks trimmed (MB), new allocators the device would not make.

**Tests.** The policy is pure and has no device: `cargo test -p scarturtlett-gpu --lib host::trim`
(the switch, the age and size rule, the idle rule and the warm floor, the line) and
`host::spare` (the window's low-water mark). On a device: `host::allocator_tests` (an old
allocator that recorded much is replaced and the old one retired; a list resets on the new one
and records again), `list::tests::the_idle_pool_gives_up_its_oldest_lists_and_their_bytes`,
`list::thin::tests` (the back lists' pool, a back list let go takes its wait), and
`procmem::tests` (the line; the upload buffer measurement). Two tests of `indirect` failed on the
RTX 3050 with and without this change (`host_list_budget_starts_empty_at_each_submission`,
`warp_batch_charges_every_execution`) and were not touched then. Found on 2026-12-05: both
assert what `VICTORY_INDIRECT_REST=1` does (a record that does not fit takes the rest of the
budget), and the switch is off by default. They now skip themselves without the switch, and CI
runs them with it.

## Lazy compare of big copies in the card's memory (`VICTORY_LAZY_COMPARE_MB`)

**What.** A copy of a title buffer in the card's memory whose shader writes are declared is
compared on the card after every submission, every declared piece (64 KiB): the skinning
passes declare the title's whole 174 MB heap written. This tree's log (RTX 3050 6 GB), per
frame: about 190 hash passes and 370 compare passes, 6,480 pieces compared (425 MB read on the
card), to find well under 1 MB changed ("copying back 0.8 MB"); the fork's log said 2.2 GB a
frame for 2.6 MB. With `VICTORY_LAZY_COMPARE_MB=<MiB>` (off unless set; `victory play` does
not set it: `--set VICTORY_LAZY_COMPARE_MB=64`), of a copy at least that large a submission
compares only the pieces found written lately (hot, `VICTORY_LAZY_HOT` compares, 64), the
pending ones that the CPU is about to send up over (forced), and the next
`VICTORY_LAZY_SWEEP` (128) of those left out, in turn round the copy (the sweep). With
`VICTORY_LAZY_NARROW=1` too, what flights write of such a copy counts, for the steps that wait
for flights or are done on the card, as its hot pieces only.

**From.** github.com/trustno1-coder/VIctory-NVIDIA, the working tree at `f5c3d243`
(`bench/fork-work/nvidia-latest`), GPL-3.0-or-later as its origin states. In the fork:
`crates/victory-gpu/src/host/lazy.rs` (313 lines), and its hooks in `host.rs`
(`CardRange::lazy`, `CardPlan::lazy_found`, `Line::blocking`/`Line::joined`/`Line::narrow`, the
hash loop and the declared loop of `card_before`, the narrowed set in `relay_land`'s line
update) and `crates/victory-gpu/src/host/card_steps.rs` (the two uses of the line's set); its
defaults in `apps/victory/src/play.rs` (64 and 1: not taken). The fork's comments credit no one
for it (the memory stack of skornuta that they credit nearby is another set of switches). The
code was read and written again for this tree's lineage (`card_before` has no scratch
`prepared` list, no batched compare, `joined_piece_runs` for the rehash), not copied.

**The same as the fork.** The rule and its switches (`VICTORY_LAZY_COMPARE_MB`,
`VICTORY_LAZY_HOT`, `VICTORY_LAZY_SWEEP`, `VICTORY_LAZY_NARROW=1`): hot pieces, pieces forced by
a send (`hold_back`: a pending piece sent over is not hashed again, its compare is forced into
this submission's, which still sees what shaders wrote there), the sweep with its cursor, mode 2
of the compare for what is picked (it stores the hash it makes), pieces found written get the
hot life, the others cool by one a compare; a merge takes only the bytes that differ from the
CPU's side. The known limit is the fork's too: shader bytes in a 4 KiB page that the CPU sends
up before the piece's compare are lost.

**Different here (ours).**

- The pure logic is `lazy::Pieces` (no device, no copy): tests first, and a model of the card
  (bytes, hashes, the three modes of the compare) that runs `card_before`'s protocol with random
  title writes, sends and shader writes, and checks that no shader write is lost or unmerged
  for more than a lap of the sweep (`ceil(pieces / sweep)` submissions that declare or send to
  the copy).
- `VICTORY_LAZY_SWEEP=0` is refused (the fork took it: a sweep of nothing leaves a piece written
  for the first time unseen for good); `VICTORY_LAZY_HOT` outside 1 to 255 is the default.
- A copy is taken only if it has a card side and is no window of the mirror; of a lean copy
  nothing is compared (it has no hashes) until `card_make_before` gives it a CPU side and
  hashes; `made_whole` forgets the state of a copy hashed whole. `hold_back` hands back the
  runs as they were when no piece among them is pending.
- The destination of a title buffer copy that `VICTORY_CARD_STEPS` does on the card is
  forced into the compare and counted hot (`lazy::force`, called where the list declares it):
  the CPU would have put those bytes into title memory at once, and the ring they lie in moves
  on every frame, so its pieces are new (never hot) each time. (The fork has no such path.)
- The counters are in the frame line (`lazy::line`), not a line of their own every five
  seconds: pieces compared of pieces alive, MB the compare read against MB it would have read
  declared in full, pieces skipped as cold, pieces forced by a send and by a card copy's
  destination (in the declared ranges, and outside them by the sweep), pieces left out of the
  rehash after sends, what was found written by how its piece was picked (hot, send, copy,
  sweep), found late (by the sweep: pieces and MB, piece bytes, an upper bound of what changed),
  the longest a piece went uncompared (ms and sweeps; the bound is a lap), and the oldest piece
  left out now. States of copies that are gone are let go there. The existing line of hash
  passes, pieces and compare passes keeps its meaning: it counts what is done.
- The narrowed set is `Line::narrow`, next to `written`, kept where `written` is (the three
  places flights join or land, and the settle); `late_blocked`, the relay wait of a read,
  `card_steps::cut_for` and `card_steps::card_steps` use `Line::blocking()`; `late_met`, the
  refresh and the stale rules keep `written`.

**What it does with what this tree has.**

- *Lean copies* (`VICTORY_CARD_LEAN`): no twin, no compare, nothing lazy: `twin` is false until
  the copy gets a CPU side and its hashes, which come before the submission's lists; the first
  hash is of the whole copy, which resets the state. A copy whose side cannot be made stays
  out of it as before (counted by `card_lean`).
- *Window mirror* (`VICTORY_WINDOW_MIRROR`): windows are views into the mirror, have no card
  side and are found by the CPU compare; `lazy::on` is false for them.
- *Relay* (`VICTORY_RELAY=2`): the compares of lazy ranges store their hashes, as every flown
  compare does; `found` runs when a flight lands (`relay_card_back`), so the hot set is one or
  two flights late and a piece found written is compared again in the next submissions, where
  the hash it stored still sees what was written meanwhile. The line's narrowed set is made
  again after each landing, with what is hot then.
- *`VICTORY_CARD_STEPS=2`*: a read the card does is of what the card holds (current). With
  `VICTORY_LAZY_NARROW` a read of a piece not written lately is not asked, and is done on the
  CPU from title memory, where a first write of its piece is not yet; destinations of copies
  the card did are forced and hot (above), so a later read of them waits or is done on the card.
- *Render targets on physical pages* (`VICTORY_ALIAS_TARGETS`): none: they are textures, which
  have no copy in the card's memory with hashes.

**Tests.** `cargo test -p scarturtlett-gpu --lib host::lazy`: the switches, a span's hot and forced
pieces, the rehash that leaves pending pieces out, forced pieces by the next compare and by
the sweep, the sweep's turns, the bound of a lap over many sizes, hot life, how found pieces
are told apart, the ages, the narrowed ranges cut to what is asked, runs with a skew, which
copies are taken, the destination of a card copy, the line's text, and the model of the card.

## Full waits that wait for nothing (`VICTORY_QUIET_WAITS`, `VICTORY_UAV_FOLD`, `VICTORY_WAIT_SHARE`), and barrier counters (`VICTORY_BARRIER_STATS`)

**What.** Every title barrier on a buffer, every pipeline sync, every barrier group and every
argument clamp's pass ended up as a UAV barrier on every resource: a "wait for idle", the card
finishing everything in flight before it goes on (a trace of the title on the RTX 3050 showed the
front end stood still for over half a frame on them). Three switches, each off unless `1`, leave
out the ones that cannot order anything the wait before them did not; a fourth counts the barriers
of every kind per frame in release builds and says what each rule left out. In the fork they are
part of the set its `play` runs with (`VICTORY_UAV_FOLD`, `VICTORY_WAIT_SHARE`,
`VICTORY_QUIET_WAITS`, with `VICTORY_CARD_ALL`: 15.7 fps without it, 17.4 to 18.4 with it, on its
route benches); this tree's `victory play` does not set them yet (`--set VICTORY_QUIET_WAITS=1`
and the others).

**From.** github.com/trustno1-coder/VIctory-NVIDIA, the working tree at `f5c3d243`
(`bench/fork-work/nvidia-latest`), GPL-3.0-or-later as its origin states: `crates/victory-gpu/src/list.rs`
(`wait_needed`, `wait_share`, `wait_shared`, `QUIET`, `uav_fold`, `fold_uavs`, `uav_waits`, and the three
places that record a full wait: `barrier`, `sync`, `barrier_groups`), `draw.rs` (`quiet_waits`, `State::quiet`,
`buffers_written`, `drew`, `wrote`, `copied`, `wait_needed`, `wrote_since_wait`, `waited`, and the waits
of the clamps), `pipeline.rs` (`Translated::writes`), `indirect.rs` and `indirect/batch.rs` (the `wait` of
the clamp passes), `list/thin.rs` (`binds_only`, `waits`, the stream's `Quiet`), and `barstat.rs` (`rb`,
`enhanced`, the line). No name is credited by the comments of that code. The code was written again
for this tree's lineage, not copied; `barstat.rs`'s estimate of the waits that dispatches' bindings
prove redundant (`Track`, `Access`) is not ported (see below).

**The rule, exactly.** Per host list, in the order it records (`quiet.rs` has the pure parts):

- *Writes.* A draw state follows one flag, "something that writes was recorded in this host list since the last
  full wait that was recorded". A fresh state has it set; so has a host list the state has not asked in yet
  (a new one after a cut, or the same one after its reset: the first wait in each host list is always kept).
  It is set by: every dispatch, whatever its shaders store to (`buffers_written`, also an indirect
  execution of a dispatch); a draw whose shaders can store to a buffer or write an image (`Translated::writes`:
  `stores` or an image store or atomic, or code that does not decode, or a host pipeline that is not known; a
  draw that only writes render targets and depth is not one: its textures move state when next used); a title's
  copy, clear or resolve of a texture (`wrote`, at the call, whether or not the host takes it); a title's copy
  to a buffer that is recorded on the card (`copied`); work of ours given to the list as `external` (the DLSS
  passes); the ambient light's passes (`State::march`, and every dispatch they follow). Ours only, noted on the
  host list for the next wait to take (`quiet::note_write`): `HostList::place_copy` and `place_source` (the
  copies on the card, whose own waits are not counted), a texture moved to a state that copies or resolves
  write (`HostList::note_write`: copy destination, resolve destination, stream out, any state not known), and
  with it the uploads, the twins' copies and the title's own copies; the hand-over of a render target's memory
  to another one, an aliasing barrier and a discard (`alias_rt`), also when it records nothing else; the
  uploads of zeros and the copies through a buffer of the alias path (`texture.rs`). Not writes: the
  clamp passes (they write their scratch buffer, which a transition orders before any execution reads it, and
  the budget, by atomics), bindings, state changes and transitions. Not in a title list at all,
  and so not marks: the card steps, the hash and compare passes, the copies that bring host copies up to date,
  the texture and card refreshes (they are recorded in the lists in front of the title's, which every
  submission runs first, and the first wait in a host list is kept), the window mirror (the CPU fills its
  pages; its tile mappings are made on the queue).
- *`VICTORY_QUIET_WAITS`.* A full wait is asked for (a title barrier on a buffer, a sync, a barrier group, the wait
  before a clamp's pass); asking marks it recorded and clears the flag. It is left out if the flag was clear.
  A clamp that then records nothing says so (`State::wrote`). With the switch on a single clamp's pass has no
  second wait after its dispatch either (the fork's has none; this tree's batched pass has none).
- *`VICTORY_UAV_FOLD`.* The UAV barriers of one title call (its own, and the wait for every resource the layer
  adds to a call that names a buffer) become one on every resource if the flag is set (and the call has one on every resource
  or names a buffer; a call with barriers on single resources only keeps them as they are), and none is kept
  if the flag is clear (`quiet::fold_uavs`); the transitions of the call stay in order at its front.
- *`VICTORY_WAIT_SHARE`* (needs `VICTORY_THIN=1`: the calls are written down, and every call between two waits
  is seen). A wait of a call that records no barrier of its own is left out if the call recorded before it on the
  same host list was a full wait that was recorded, with only bindings between (`binds_only`: topology,
  stencil reference, depth bounds, tables, constants, root views, pipeline, viewports, scissors, blend
  factor, heaps, index and vertex buffers). Anything else, and the start of every stream, is other work.

**Different here (ours).**

- The marks above that are ours (the host list's own note, `HostList::quiet_marks`, a flag and a bit it clears
  at its reset; the aliasing hand-over; the copies on the card; the uploads of zeros): what the fork has
  does not exist in this lineage, or is not marked there. Each of them was marked where it was not clear
  that a transition orders what it writes: unsure is a write.
- The clamp's waits are UAV barriers on every resource here (the fork's are on the buffers the pass reads,
  and its single clamp's pass has no wait after its dispatch). With `VICTORY_QUIET_WAITS` off they are as they
  were: two for a single clamp's pass, one for a batched pass. With it on the one before a pass follows the
  rule, and a single clamp's second one is left out (counted); a pass that could not be recorded takes its
  wait back (`State::wrote`), which the fork does for the single clamp only.
- Nothing is followed (no flag, no note on a host list, no stream) unless a rule is on or
  `VICTORY_BARRIER_STATS=1`: with none, a list is recorded as before.
- `barstat.rs`: the counters of `ResourceBarrier` calls by kind (transition, UAV on every resource and on one,
  aliasing) go through `barstat::rb` at every place the layer records one, outside the tests, the replayer, the
  clamp benchmark and the diagnostics capture of textures (`capture.rs`); the
  fork's `Track` (an estimate of the title's waits that the bindings of the next dispatch prove redundant) and
  `barstat_access` are not ported: the rules above are what is tried first.
- `VICTORY_QUIET_WAITS=1` and its siblings are read as the fork reads them (`1` only), not as `switch::on`.

**Known limit, as in the fork.** A read is not a write: a draw whose shaders only read a buffer, then a wait
left out, then a dispatch that writes that buffer, has nothing between the draw's reads and the dispatch's writes
(the wait left out was the only one). A picture error that shows up with a rule on and not off, in a pass
that a compute pass writes the data of after a draw read it, is that.

**Counters** (`barstat.rs`, in the frame-rate block of lines, every second):

- With `VICTORY_BARRIER_STATS=1`, `barrier stats per frame (VICTORY_BARRIER_STATS=1): ResourceBarrier calls N
  with barriers: transition T, UAV on every resource G, UAV on one resource R, aliasing A; enhanced Barrier
  calls E with global, buffer, texture; full waits the title's calls asked for X (...): recorded Y; left out (on
  or "off: would be") by VICTORY_QUIET_WAITS ..., by VICTORY_UAV_FOLD ... covered by another of the same call and ... with
  nothing written since the last, by VICTORY_WAIT_SHARE ...; the argument clamps' waits: A asked for, B left out`.
  With a rule off the line says what it would leave out; the waits of the clamps count the one before the pass by
  the state, the one after a single clamp's pass as left out under the rule.
- With a rule on and no statistics, the rules' part alone: `waits per frame, full waits the title's calls asked for ...`.

**Tests.** The rules are pure and have no device: `cargo test -p scarturtlett-gpu --lib quiet::` (the flag, the first
wait of a list, a wait asked and not recorded, the fold, the share, the stream on this thread), `barstat::`
(the text), `list::thin::tests::only_bindings_may_stand_between_two_shared_waits`, `pipeline::tests::a_program_writes_...`
(code with image stores, atomics, loads, unknown). With a device: `list::tests` (`with_no_rule_on_every_barrier...`,
`the_quiet_rule_leaves_out_a_wait_after_nothing_written`, `syncs_and_barrier_groups_are_left_out_...`,
`the_fold_makes_one_wait_...`, `a_wait_straight_after_a_wait_of_a_written_down_list_is_shared`), `draw` (the draw state
with two host lists), and on WARP `indirect::tests::warp_clamps_without_the_waits_still_run_and_charge_the_budget` (two
clamps, no wait before or after either, one list: every record runs, the budget adds up; no error of the debug layer with
`VICTORY_D3D12_DEBUG=1 VICTORY_D3D12_WARP=1` in a diagnostics build). The `list`, `draw`, `indirect` and `pipeline`
tests of a diagnostics build with the debug layer on and WARP: the two failures listed above, and
`pipeline::host::tests::depth_bounds_pipeline_loads_and_filters_draws` (WARP has no depth bounds), as without this
change; the debug layer's message queue is shared by the tests that run together, so one of
`host_list_batches` and `host_list_records_held_runs` fails now and then in a full run and passes alone.

## AMD FSR 3 frame generation with DLSS upscaling (`VICTORY_FSR_FRAMEGEN`, `--fg-type`)

**What.** Frame generation on a card that has no DLSS Frame Generation (an RTX 30, here an RTX 3050 6 GB): AMD's
FidelityFX frame generation and its frame interpolation swap chain, one generated frame between each two the title
renders (2x), with DLSS doing the upscaling. AMD's two signed DLLs (`amd_fidelityfx_loader_dx12.dll`,
`amd_fidelityfx_framegeneration_dx12.dll`, FidelityFX SDK 2.x, AMD's own licence) are loaded at run time from a
folder of the user's and are never in this repository or fetched by this program (no `get-fsr`).

**From.** github.com/trustno1-coder/VIctory-NVIDIA, the checkout at `f5c3d243` (GPL-3.0-or-later):

- `crates/victory-gpu/src/streamline/fsr.rs` (the FidelityFX ABI structures and constants, the signature-checked
  load, the swap chain, the context made at the first upscaling and again on other sizes, `retire`, the prepare
  dispatch and the configuration at every present, the counters and their line);
- `crates/victory-gpu/src/streamline.rs`: `fsr_needs_dlss` and the start's guards (here `fsr::refusal`, `init_fsr`),
  `Noted`/`Inputs`/`fresh_inputs`, the optional snapshot of depth and motion vectors (`FgSnapshot`, its fence),
  `framegen_live`, `shown_per_frame`, the frame-rate line's FSR 3 text, `check_present_with_fsr`'s idea;
- `crates/victory-gpu/src/host.rs`: the swap chain made by `fsr::swap_chain` in `presenter()` before Streamline's
  factory, `fsr::before_present` last in the presenting list before `copy.close()`, `Deferred::fg_snapshots`;
- `apps/victory/src/play.rs`: `--fg-type`, `fidelityfx_dir`, the settings rule with frame generation (texture room
  percent 80 on from the start, 86 ready but off), `VICTORY_FIDELITYFX_DIR` among the kept paths;
- `crates/victory-gpu/src/host/menu.rs`: the F1 menu's FRAME GEN TYPE.

The fork's comments credit no one by name for this; they cite AMD's FidelityFX SDK headers (`ffx_api.h`,
`ffx_framegeneration.h`, `ffx_api_dx12.h`, `ffx_api_framegeneration_dx12.h`, MIT) for the layouts and Streamline's rule
for the no-Alt+Enter window association. The title's own FidelityFX layouts (`victory-hle`'s `fidelityfx.rs`) are
DexNom's, as already credited there; nothing of it changes.

**Same as the fork.** The structure layouts and their size assertions, the signature check of both DLLs before
`LoadLibraryExW` (own folder and System32 only), `ffxCreateContext` of the swap chain on our queue and of the frame
generation context (creation flags from the title's upscaler's flags, HDR only for a float back buffer, the colour
without the interface's format), the prepare dispatch (camera as the title gives it to its upscaler) recorded in the
presenting list, `ffxConfigure` at every present with the generation callback, the context retired (and the swap chain
drained) before sizes change, the colour without the interface (the copy in front of the title's interface composite,
`before_target_draw`, already here for DLSS Frame Generation; or the base plane of Series S), the counter line
`FSR 3 frame generation: N presents with it on (H with the colour without the interface), M off, F prepare dispatches
failed` every tenth frame-rate line, `VICTORY_FSR_FRAMEGEN_DEBUG=1`, never both backends, DLSS upscaling required
(not DLAA: the title's own FidelityFX beside AMD's libraries stopped it at the start in the fork's runs), and no
frame generation without the line of submissions (`VICTORY_THIN=1` or `VICTORY_ASYNC_SUBMIT=1`).

**Left out.** The FSR 4 provider (`VICTORY_FSR_FRAMEGEN=4`, `fsr4`, `fsr/camera.rs`, the PC FidelityFX upscaler), the
generation rectangle (`fg_rect.rs`, `VICTORY_FG_RECT`: the rectangle is the whole back buffer), the movie
classification (the fork does not gate on it either), the fetcher and its questions (`get-fsr`, `offer_fsr`,
`Get-AMD-FSR.cmd`: no downloads), the start's notice drawn on the picture (the log says the same), MFG Unlocker.

**Different here.**

- *Where the choice is made.* `auto` (the default) asks for DLSS Frame Generation and for FSR 3 together
  (`VICTORY_FRAMEGEN=1`, `VICTORY_FSR_FRAMEGEN=1`); `streamline::init` asks Streamline, and where DLSS Frame Generation
  is ready the AMD DLLs are not even loaded ("stays off: DLSS Frame Generation runs on this card"); where it is not
  (this card) FSR 3 has the presents (`fsr::backend`). `--fg-type fsr` asks FSR 3 only; `dlss` DLSS only. Pure rules,
  tested: `fsr::backend`, `fsr::refusal`, `play::settings`.
- *When it is asked.* FSR 3 swaps our swap chain for FidelityFX's, which has a cost even with nothing generated, so a
  plain start (frame generation ready by default as before) does not ask for it: only `--framegen N` (or the F1 menu's
  saved choice), or `--fg-type fsr` (ready, off, the F1 menu switches it). Without AMD's files, DLSS upscaling, or
  with DLAA, it is not asked and `play` says why.
- *The folder.* `VICTORY_FIDELITYFX_DIR`, else `amd-fidelityfx` under the settings folder, else beside the program
  (`fidelityfx`, `amd-sdk\FidelityFX\bin`, the program's own folder); `play` puts the one it found into the
  environment and keeps it across a restart (`KEPT`). The layer's own default is a `fidelityfx` folder beside the exe.
- *The inputs* (colour is not an input: FidelityFX takes the presented back buffer; the interface-free colour is the
  copy above). Depth and motion vectors are those of the upscaling the title asked DLSS for, noted on the host list
  where DLSS records (`streamline::upscale`, `note`), made the latest at submission (`submitted`, in submission
  order) and handed to the next present (`fresh_inputs`), with the camera, jitter, motion scale and the frame time of
  the title's dispatch. A title texture whose host copy is committed is read in place, in the state the submissions
  left it in (as DLSS Frame Generation's tags are). A target on physical pages (`VICTORY_ALIAS_TARGETS`: a reserved
  texture whose tiles another target may take after the upscaling) is **copied at the upscaling** into a pair of
  committed textures of ours (`FgSnapshot`, at most six pairs in flight, held by the list until it is reset, freed
  after a fence signalled behind the presents that read them) and the present reads the copy, always as a copy's
  destination; `VICTORY_FRAMEGEN_SNAPSHOT=1` copies always. Counted: `depth and motion vectors: N frames used in place,
  C copied at the upscaling (their textures stand on physical pages), R copies not made` (a frame whose copy could
  not be made gives frame generation nothing and runs without it). Lean copies and the window mirror are
  not inputs: they are title-memory copies, and depth and motion are render targets or textures.
- *The presenting list and the relay.* The prepare dispatch goes last in the list that copies the frame to the back
  buffer and draws the panel and menu (they are drawn before it, so FidelityFX tells them from the scene by the
  colour without the interface, as it does the title's own interface), on the queue the swap chain was made on; with
  presents sent ahead (`late_free_present`) the list is the one of that flight. The relay (`VICTORY_RELAY=2`) and
  asynchronous submission only decide when lists reach the queue: the line of submissions orders the lists that wrote
  the textures before the present's, which is why it is required.
- *The copy in front of the interface composite* is taken only while frame generation is on (the fork also took it
  ready but off).
- *Memory.* What FSR 3 holds of the card is measured where it is made, as the system counts the process before and
  after the step (`fsr::took`: the process's other allocations in between are in it, so about): the swap chain and the
  context, by the card's own memory and the PC's shared memory, plus the copies of its inputs (counted exactly). It is
  said in the log where it is made (with `host: video memory as the system counts it`), in the frame-rate line every
  tenth line (`FSR 3 frame generation: ...; holding N MB of the card's own memory and M MB of the PC's shared memory
  (swap chain a + b MB, context c + d MB, copies of its inputs e MB; ...)`), in `procmem: shared memory:` (a
  ` | frame generation (FSR 3, ...)` part, only while it holds something), and once a second in `host: memory now:`
  (`of that frame generation (FSR 3) holds ...`). Measured on an RTX 3050 6 GB, `victory upscaler-check --present`
  (2026-12-02): 2560x1440 with the scene at 1706x960: swap chain 51 MB + 29 MB shared, context 148 MB, 199 MB in all;
  1280x720: 17 + 90 = 107 MB. The texture room: `play` sets `VICTORY_TEXTURE_ROOM_PERCENT` 80 (on from the start) or
  86 (ready, off) as for DLSS Frame Generation unless it is already set, and the layer's automatic line (no percent
  set) leaves `fsr::reserve` (256 MiB) while FSR 3 is to run and its context is not made yet
  (`resource::room_line_with`; after that the card's use has it). The fork's `VICTORY_FRAMEGEN_ROOM_RESERVE` is not
  ported. 80 holds back about a fifth of a 5.2 GB budget for a 199 MB need: `--set VICTORY_TEXTURE_ROOM_PERCENT=88`
  gives textures about 400 MB back on this card.
- *Fallbacks, never a stop.* Folder or file missing, a signature that is not valid, a DLL that does not load, no DLSS
  upscaling, DLSS Frame Generation ready, no line of submissions: logged, FSR 3 off, our plain swap chain and present.
  The swap chain not made by FidelityFX: made as before. The context not made or the prepare dispatch failing: that
  present is plain (counted: `prepare dispatches failed`, `off`), a context refused for a size is not asked again for
  it. No upscaling since the last present (a menu, a load): that present is plain.

**Switches** (all off or unset by default): `VICTORY_FSR_FRAMEGEN=1`, `VICTORY_FIDELITYFX_DIR`,
`VICTORY_FSR_FRAMEGEN_DEBUG=1` (tear and pacing lines), `VICTORY_FRAMEGEN_SNAPSHOT=1`, the existing
`VICTORY_FRAMEGEN_X` (FSR 3 shows 2 for any asked), `VICTORY_FRAMEGEN_HUDLESS=0`; `play --fg-type auto|dlss|fsr`
and the F1 menu's FRAME GEN TYPE.

**Tests.** `cargo test -p scarturtlett-gpu --lib streamline::fsr` (layouts, states and formats, the backend choice, the
refusals, the folder, memory arithmetic, the context flags, the reserve), `resource::tests::room_line`,
`procmem::tests::the_shared_line_says_what_frame_generation_holds...`, `cargo test -p scarturtlett play::` (the choice of
type, the settings, the folder lookup, the kept path). With a device and the AMD files, no title:
`VICTORY_STREAMLINE_DIR=... VICTORY_FIDELITYFX_DIR=... VICTORY_FSR_FRAMEGEN=1 scarturtlett upscaler-check --present --output
2560x1440` (180 presents through FidelityFX's swap chain with stand-in depth and motion vectors; 2026-12-02 on the
RTX 3050: 180 on, 0 off, 0 prepare dispatches failed, the device fine).

## Textures in the PC's memory cut from blocks (`VICTORY_PC_TEXTURE_BLOCKS`)

**What.** With `VICTORY_TEXTURES_IN_PC=1`, the host copy of a texture the title fills
that is made while the card has no room goes into the PC's memory (see the entry on the
memory lines above). Each such texture was a committed resource of its own in a custom
heap of the PC's pool (`resource.rs` `host_texture_made`), and each paid for its
creation, a synchronous `MakeResident` (`host::resident`) and `host::mapped` (a copy on a
queue of its own, waited for under a global lock) on the thread that made it. One scene
of 90 seconds made 43,428 textures (4.6 GB) with some 35,000 creations and releases,
23 seconds of creation in all and sixteen frames of a quarter of a second or more. Now
those textures are cut from blocks of 64 MiB of that same memory (`pool/pc.rs`): a block
is made resident and mapped once, and the pieces of textures that are let go are used
again.

**From.** The idea (a block pool for the PC-side upload buffers, and a block made outside
the lock the other threads take) is the one in the ProjectLeonida/mandy fork's pull
requests 2693 and 2857, as it was described to this project; the fork's code was not
read and none of it is here. The allocator is this tree's own (`pool.rs` `Pool`, the same
that cuts the card's texture blocks and the staging blocks: ranges that join again, pieces
that rest 2.5 seconds before they are used again, empty blocks kept up to a number).

**The same as the card's texture blocks.** 64 MiB blocks of heaps made with
`CREATE_NOT_RESIDENT`, made resident and mapped before the first piece is cut; the same
`Ranges`, `REST` and spares; the piece given back when the last reference to the texture
goes (`pool::Reclaim`); textures longer than half a block are not cut.

**Different here.**

- The memory is the PC's (a custom heap, pool L0, no CPU access), and the heap's flag is
  `ALLOW_ONLY_NON_RT_DS_TEXTURES`: only textures with no target, depth or unordered access
  go there (`resource.rs` already asks for exactly those), so resource heap tier 1 is
  enough. A device without a heap tier, a texture with more than one sample, one the host
  will not size, a block the system refuses (asked for again after half a second) and a
  placement the system refuses (after four refusals with none ever placed, all of
  them for the run) are made one by one as committed textures, as before.
- Every texture lies at a multiple of 64 KiB (no 4 KiB placement and so no guard at the
  block's end: the reads past a small texture's piece were seen only with 4 KiB multiples).
- **A block is made outside the pool's lock.** The card's pool makes a block with its lock
  held (the thread that gives a piece back waits for it). Here the pool is locked for a
  moment to take a piece; a thread that finds no place makes the block holding only the
  makers' lock, so one miss makes one block (threads that missed together wait for it and
  find their piece in it), and the block and its first piece are put in under one lock.
  Block creation, `MakeResident` and `mapped` never run under a lock another thread needs
  except `mapped`'s own global one, which it always held.
- **One block ahead.** When no block is empty and under a quarter of a block is free, a
  thread of its own makes the next block, so that the thread that renders seldom makes one.
- The empty blocks kept are the PC's own number (2, 1 under pressure, 0 when the system's
  commit is short or an allocation just failed), not the card's (`Pool::spares`): the card
  being over its budget is no reason to give back PC memory.
- **No aliasing barrier**, as for the committed textures in the PC's memory: `host::may_alias`
  asks the heap's properties (`host::in_pcs_memory`), which a placed texture answers with
  its block's (custom, L0), so the barrier is left out for it too. That is safe here: a
  piece is used again only after it rested, and a texture is uploaded whole before anything
  reads it.
- Not in the card's books: the blocks are not in `pool::texture_room`, the gate's terms or
  the card's memory lines; the texture's bytes count as the PC's (`HostTexture`), and the
  `shared memory:` line names the blocks' bytes for those textures (`procmem::named_in_pc`).

**Switch.** `VICTORY_PC_TEXTURE_BLOCKS` (on unless `0`; read once, `pool/pc.rs` `on`):
`0` makes every texture in the PC's memory a committed resource of its own again, exactly
as before. `play` does not set it; `--set VICTORY_PC_TEXTURE_BLOCKS=0` is the other side
of an A/B. It does nothing while `VICTORY_TEXTURES_IN_PC` is not `1`.

**What stays held, and what was tried (`VICTORY_PC_BLOCK_MB`).** In the measured scene the
blocks held 2,048 MB for 915 MB of textures, and none was ever given back: a block goes to the
system only when every texture cut from it is gone, and each still held some. Nothing is
moved. `Pool` already cuts each piece from the first block (lowest in the pool) with a place,
so the blocks above take nothing new and drain as their textures go. A replay of the churn
on the real blocks (`pool/pc.rs` `the_churn_strands_blocks...`, 1.8 GB alive cut to 0.9 GB with the textures
going at random, then a texture cut as another goes, 480 a second; numbers in
`docs/perf/log/2026-12-02-pc-block-waste.md`) says: the first block with a place is the best
placement tried, the fullest block first (`VICTORY_POOL_FULLEST` for the card's blocks) held
more at every look and is not used; blocks of 16 MiB held 21% less than blocks of 64 MiB a
hundred seconds after the shrink, and only 3% less where one texture in twenty outlives the
scene. `VICTORY_PC_BLOCK_MB` (8 to 64, 64 unless set; read once, `pool/pc.rs` `block`) sets
the size of the blocks made, to measure that in the title; a texture of more than half a block
is made one by one as before, and `play` does not set it. Unchanged: the pieces rest 2.5 s
before they are used again, two empty blocks stay, one block is made ahead.

**Log.** Every five seconds, after the `textures in the PC's memory` line:
`textures in the PC's memory cut from blocks`: the size of a block, blocks and MB, free, held,
resting, by how full the blocks are (how many hold under a quarter, to a half, to three
quarters, more, and the MB they hold: blocks held by a few pieces show in the first), blocks
made (of them ahead of need) and given back, textures cut and why some were made one by
one. And one line for each block made: `a block of 64 MB of the PC's memory made for
textures`, with the blocks there are then.

**Tests.** `cargo test -p scarturtlett-gpu --lib pool::pc` (placement, no overlap, reuse
after the rest, a block made with the pool unlocked and once for threads that miss
together, too large, a refused block, the block ahead, spares, an emptied block going at the
next cut, the switches, the size of a block, how full the blocks are, the heap tier, the line,
the replay of the churn with each placement and size) and `procmem::tests::textures_cut_from_blocks`; on a card,
`cargo test -p scarturtlett-gpu --lib -- --ignored --nocapture --test-threads=1 pool::pc` (textures cut
from blocks lie in the PC's memory and take no aliasing barrier, a block is made resident
once however many textures it holds, the card writes and reads back what it is given there,
places given back are used again in their block; and
the cost of 600 textures of about 100 KB one by one against cut from blocks, see
`docs/perf/log/2026-12-02-pc-texture-blocks.md`). Not measured in a run of the title.

## Upload memory for lists cut from blocks (`VICTORY_UPLOAD_BLOCKS`)

**What.** A host list needs upload memory all the time: scratch for its constants and
rectangles (`HostList::scratch`, chunks of 256 KiB and 4 MiB) and a buffer for each copy into
a texture that the CPU fills (`HostList::upload_cpu`, the zeros of new textures and levels, and
`HostList::upload` for a title buffer copied into a texture). Each was an upload buffer of its
own, created `CREATE_NOT_RESIDENT` and made resident with a synchronous `MakeResident`
(`host::resident`, some half a millisecond) on the thread that asked. Chunks were kept for the
next list only when one of exactly the same size was asked for and less than 128 MB were kept
(`Spare`), so a burst of lists made and freed them again and again. Now they are ranges of
blocks of 64 MiB (`pool/upload.rs`): a block is one upload buffer, made resident and mapped
once and mapped for the CPU for good, and a range is the block's resource, an offset (a
multiple of 512) and a pointer. The reasons to believe this is where the waits come from, and
what was measured, are in `docs/perf/log/2026-12-02-upload-blocks.md`.

**From.** The idea (a pool of upload buffers cut from 64 MiB blocks made resident once, reuse
gated on the card having finished, two empty blocks kept, one under pressure, none while the
commit is short) is that of the ProjectLeonida/mandy fork's two commits `0a2c75d` and
`b759677` (its small-buffer pool; the fork measured the translating threads' time making
buffers going from 238 to 14.5 ms a second). Only the two commit pages were read, for that
idea; none of the fork's code was read, run or used. The allocator is this tree's own: the same
`Ranges` the card's texture blocks and `pool/pc.rs` use.

**Different from the fork, and why.**

- Ranges of one buffer per block, not placed buffers: the callers already take a resource and
  an offset (`scratch` returned one) and a range costs no resource. A device that cannot place
  anything is no problem. Upload memory is in one state for good (generic read), so ranges in
  use by different lists never disagree about the buffer's state; buffers the card writes (the
  shared and card buffers, `shared_buffer`/`uav_buffer`) would, and are not cut from blocks.
- **Reuse is gated on the card having finished, as a fence and not a timer.** A range goes back
  when the list that holds it is reset or let go; the host resets a list only after its last
  submission was waited for, which is what the chunks kept for the next list went by. As a second
  guard against a list let go in the air, a range given back is stamped with the newest submission
  begun at that moment (`host::submissions`) and is cut again only once that one has finished:
  at once in the usual case. (The fork adds a lag after that, as `host::retire` does for
  objects the title lets go; none is added here, which keeps the rule the chunks went by.)
- **Not zeroed when used again** (the fork zeroes a piece when it is handed out again). Every
  caller writes all the bytes the card reads (the zeros are written by the caller;
  `HostList::defer_fill_buffer` fills the whole range; scratch was never zero once a chunk was
  kept). Zeroing 1.5 MB twice per copy would cost more than the creation it saves.
- **A block is made outside the allocator's lock** and by one thread at a time (a miss makes one
  block, threads that missed together find their range in it), as `pool/pc.rs` does, and **one
  block is made ahead** on a thread of its own when no block is empty and under a quarter of a
  block is free.
- **The empty blocks kept are the old spare chunks' limit**: two (128 MB, `SPARE_MOST`), sixteen
  (1 GiB, `SPARE_KEPT`) while `keep_freed` and the host has room, one under the system's memory
  pressure, none while its commit is short (`pool::room` once a second, and `free_spares` after
  `E_OUTOFMEMORY`). Ranges are cut from the block with the least room that has a place, so the
  others drain and can go. A block with a range waiting for the card is not empty.
- Not for what is long: a request over 16 MiB (a quarter of a block), a block the system refused
  (asked for again after half a second), movie planes (`plane_upload`, which the caller copies from
  by the buffer alone) and every request with the switch off are upload buffers of their own
  (`take_loose_chunk`, `upload_buffer`), as before. With `VICTORY_CARD_STEPS=2`, `HostList::upload`
  (the buffer the card may fill) still makes a shared buffer of its own: it is not upload memory.

**Switch.** `VICTORY_UPLOAD_BLOCKS` (on unless `0`; read once, `pool/upload.rs` `on`): `0` makes
every one an upload buffer of its own again, exactly as before. `play` does not set it;
`--set VICTORY_UPLOAD_BLOCKS=0` is the other side of an A/B.

**Log.** Every five seconds, after the `asked again after E_OUTOFMEMORY` line: `upload memory
cut from blocks`: blocks and MB, free, in use, given back and waiting for the card, blocks made
(of them ahead of need), ranges served and their bytes, and how many requests were made one by
one instead (too long, no block), with all upload buffers made one by one since the start by any
caller (`host::MADE`). One line for each block made. And, always on and for every caller, the line
`new memory waited for, by the line that asked for it`: the file and line of the ten callers
of `resident`/`mapped` that waited longest, with their calls and milliseconds (the buffers take
the line of *their* caller, so scratch chunks, list uploads, shared buffers, card buffers and
textures tell apart).

**Tests.** `cargo test -p scarturtlett-gpu --lib pool::upload` (one block for many ranges, offsets
and sizes at multiples of 512, no overlap with the card finishing submissions as it goes, a range
given back in the air is not cut before its submission has finished and is after, too long,
fullest block first, spares and what waits is not empty, one block for threads that miss together,
a block made with the lock free, a refused block, the block ahead, the spares, the switch, the
line) and `host::sites_tests`; on a card, `cargo test -p scarturtlett-gpu --lib -- --ignored
--nocapture --test-threads=1 pool::upload upload_block_tests` (a host list takes its scratch and an upload from blocks, the CPU writes them, the card copies them out and reads them at the offsets the list says, and they go back at its reset and come again at the same places; 300 ranges are cut from one block that is made
resident and mapped once, the card reads through a copy what the CPU wrote in each, ranges given
back are cut again with other bytes without a block being made and read right, ranges given back
for a submission the card has not finished are not touched by what is cut meanwhile; and the cost of
600 chunks of 256 KiB one by one against cut from blocks). Not measured in a run of the title.
