# 2026-12-02: the least size and the most bytes of title buffers copied to the card (`VICTORY_CARD_BUFFERS_MIN_KB`, `VICTORY_CARD_BUFFERS_MB`)

**Hypothesis.** The card reads 3 to 6 GB/s across PCIe in the measured scene (`nvidia-smi dmon`,
`rxpci`), and is 95 to 98% busy. Two limits decide which title buffers get a copy in the card's
memory (`shadow.rs::card_limits`): the least size (`VICTORY_CARD_BUFFERS_MIN_KB=64` from `play`,
the F1 menu offers 1024) and the most bytes (941 MB on this card's budget of 5,233 MB; the
`host copies in the card's memory` line read 982 MB, which looked like the cap). (1) 1024 KiB:
fewer copies and fewer compares on the card; (2) 1,400 MB: more buffers on the card, fewer
reads across the bus.

**Command.** The measured `cell` route (`run-variant-fg.ps1`, unchanged), main's release build,
`--set VICTORY_DLSS_PRESET=e` on both sides (see `2026-12-02-dlss-preset-e.md`), interleaved,
three runs each: `ebase` against `ecb1024` (`VICTORY_CARD_BUFFERS_MIN_KB=1024`), then `ebase2`
against `ecbmb1400` (`VICTORY_CARD_BUFFERS_MB=1400`). PresentMon 2.6 from the moment the scene is
seen, 100 s.

**Result.**

| | mean fps | p90 ms | p99 ms | >= 100 ms | card busy ms / present | process VRAM MB, median |
|---|---|---|---|---|---|---|
| ebase | 29.0, 28.6, 27.7 | 64.9, 67.4, 68.6 | 115, 123, 131 | 51, 68, 64 | 30.7, 30.4, 31.6 | 4,542; 4,664; 4,662 |
| MIN_KB=1024 | 23.1, 23.4, 22.7 | 89.1, 87.5, 91.4 | 145, 146, 146 | 146, 117, 138 | 38.3, 38.0, 38.7 | 4,254; 4,391; 4,232 |
| ebase2 | 29.0, 28.9, 28.5 | 66.3, 65.8, 67.1 | 124, 124, 120 | 69, 66, 62 | 30.4, 30.4, 30.7 | 4,678; 4,742; 4,518 |
| MB=1400 | 28.6, 28.8, 28.7 | 66.6, 65.4, 66.4 | 118, 116, 118 | 66, 65, 67 | 30.8, 30.4, 30.6 | 4,627; 4,602; 4,664 |

**Verdict.** Both refuted; `play`'s 64 KiB and the budget's cap stay.

- 1024 KiB costs a fifth of the frame rate: the buffers left in the PC's memory are read by
  shaders across the bus every frame, and the card's busy time per present rises by a quarter.
  The menu's 1024 entry is a slower setting, not a lighter one.
- 1,400 MB changes nothing: the copies stay at 981 MB, so the cap was not binding (the 982 MB
  of the log line is under the 941 MB cap plus copies the cap does not count).
