# Frame capture and replay

One frame of the host's D3D12 work can be written down while the title runs
and then run again without the title, to see what it costs the card and to try
changes on it in seconds. The code is `crates/scarturtlett-gpu/src/replay/`
(recorder, capture format, replay, edits) and `apps/scarturtlett/src/replay.rs`
(the command). Both exist only in builds with the `diagnostics` feature:

```powershell
cargo build --profile diag -p scarturtlett --features diagnostics
```

## Recording

Set these before `scarturtlett play`; without `VICTORY_RECORD` nothing is hooked.

| Switch | Meaning |
|---|---|
| `VICTORY_RECORD=<folder>` | Turns the recorder on. Captures go to `capture-<n>` in the folder. |
| `VICTORY_RECORD_AT` | When to capture: seconds after the device was made (`90`), or a present number (`f2400`). Unset: when a file named `go` appears in the folder (that file works in the other cases too). |
| `VICTORY_RECORD_FRAMES` | Frames to capture (default 1). |
| `VICTORY_RECORD_ALWAYS=1` | Record lists from the start, not only when a capture is near: for lists recorded long before they run. |

## Replaying

```powershell
scarturtlett replay <folder or capture> [--loops 5] [--timing lists|detailed] [--compare]
```

The folder given as `VICTORY_RECORD` replays its last capture. The frame is run
`--loops` times; what a run changed is put back between runs unless
`--no-restore`. `--timing detailed` times each command (and lists the `--top`
slowest pipelines). The picture is written to `replay.png` in the capture
(`--image` to change it); `--compare` runs the frame unchanged first and prints
both.

Experiments (each changes the recorded frame, not the runtime):
`--no-barriers`, `--merge-barriers`, `--skip-clamps`, `--batch-clamps [n]`,
`--skip-hash-passes`, `--buffers as-recorded|vram|sysmem` (with
`--only-buffers` filters), `--one-submit`, `--no-merge`, `--wait-all`,
`--wait-lists`, `--pace <ms>`, `--awake`. `scarturtlett replay --help` lists
them all with their meaning.

`crates/scarturtlett-gpu/examples/capture_probe.rs` reads a capture and says
what a recorded frame bound for one draw.
