# 2026-12-02: textures without room tried in a free piece of a card block first (`VICTORY_IN_PC_CARD_PIECES`, not merged)

**Hypothesis.** With `VICTORY_TEXTURES_IN_PC=1`, once the texture queue says the card has no
room, every new texture goes to the PC's memory (`draw.rs`, `InPc`), and
`resource.rs::host_texture_made` never tries the card's texture blocks. In a run of the
upload-blocks build (`g2-1`) the card's blocks held 1,792 MB with 676 MB free while 2.7 GB of
textures had been made in the PC's memory, and the card was about 95% busy at about 34 ms a
present. Textures the GPU reads across PCIe are slow to sample; placing them in free pieces of
blocks that already exist would move them to the card's memory without making a block.

**Change** (branch `g4-card-free-pieces`, 43032c2, on main fe9b428). Under `InPc`, a texture that
the card pool would take is first cut from a free piece of an existing card block, never making
a new block (`pool::texture_in_free_piece`, forced `Grow::No`); only if none fits does it go to
the PC as before. `VICTORY_IN_PC_CARD_PIECES=0` takes the old path exactly.

**Command.** The measured `cell` route (`run-variant-fg.ps1`, unchanged: Series S, DLSS
performance, FSR 3 frame generation x2, 30 fps), the same exe for both sides
(`bench\bin-g4\scarturtlett.exe`), interleaved: `g4off` (`--set VICTORY_IN_PC_CARD_PIECES=0`) and
`g4` (default), three runs each. PresentMon 2.6 from the moment the scene is seen, 100 s;
`typeperf` for the adapter's memory; `nvidia-smi dmon -s ut` for SM use and PCIe traffic.

**Result.**

| | mean fps | p90 ms | p99 ms | >= 100 ms | >= 250 ms | GPU busy ms / present | PCIe rx MB/s, mean | process VRAM MB, median / samples over budget | adapter shared MB, median | textures alive in the PC at the end |
|---|---|---|---|---|---|---|---|---|---|---|
| off | 26.4, 27.2, 26.9 | 77.8, 71.6, 71.9 | 152, 136, 139 | 104, 79, 79 | 3, 8, 3 | 32.6, 32.6, 32.8 | 3,000; 3,070; 3,140 | 4,855 / 43%; 4,728 / 0%; 4,730 / 0% | 6,586; 6,448; 6,543 | 925; 1,028; 920 MB |
| on | 27.7, 27.4, 27.5 | 72.4, 71.3, 69.7 | 128, 137, 130 | 72, 80, 78 | 1, 3, 1 | 32.0, 32.2, 32.5 | 3,200; 2,910; 3,120 | 5,376 / 97%; 5,370 / 97%; 5,332 / 90% | 6,192; 6,135; 5,823 | 382; 414; 505 MB |

With the switch on, 46,000 to 52,000 textures (4.6 to 5.2 GB over the run) went into free pieces of
card blocks instead of the PC; 19,000 to 25,000 found none and went to the PC.

**Verdict.** Refuted as a frame-time fix, and not merged.

- Textures alive in the PC's memory fell by about half, but PCIe traffic into the card and the
  card's busy time per present did not change: textures in the PC's memory are not what keeps
  the card busy.
- Frames moved by about 2% (mean fps) with fewer frames of 100 ms and more. That is a small
  gain, inside the spread of earlier runs.
- The process's dedicated memory rose by about 550 MB and sat over the system's budget in 90 to
  97% of the samples, against 0 to 43% without it. Blocks that kept getting new textures stopped
  emptying, so fewer went back to the card. Over its budget the system may move the process's
  memory out on its own, which costs more than the gain.
- The free part of the card's blocks stays as the room the queue and the sweep count on.
