# Testing guide

This page is for people who run scarturtlett on their own PC and tell us what
happened. You do not need to read or write code. A report from a card we do not
own is worth more to the project than most patches: the runtime is developed on
one laptop (an RTX 3050 6 GB), and every other card is known only through
reports like yours.

The project's main goal is to **use less RAM and less VRAM**. The most useful
reports say how much memory a session used and where it ran out.

## What you need

- Windows 11 and a D3D12 graphics card. NVIDIA is the tested path; AMD and Intel
  reports are welcome and are expected to find problems.
- Your own, legally obtained copy of the game, in a folder outside this
  repository. The project gives no game files and no help in getting them.
- [Git](https://git-scm.com) and Rust from [rustup](https://rustup.rs).
- Free disk for the build and the caches (several GB of each).

## Rules for testers

- **Never upload game files**: no executables, archives, shader caches, memory
  dumps, captures from frame debuggers or extracted assets, in an issue or
  anywhere else in the project. Describe a visual defect in words; attach one
  cropped screenshot only when words cannot show it, and no video.
- **Never post a link to the game.** Issues that do are deleted.
- Read your report before you send it. The collection script hides your Windows
  user name; anything else you would not make public (a folder name, a
  machine name) is yours to remove.
- One report per session. Do not add "same here" comments without your data.

## 1. Build

```powershell
git clone <repository url>
cd scarturtlett
cargo build --release
```

The first build takes a few minutes. It makes `target\release\scarturtlett.exe`
and `target\release\scarturtlett-bench.exe`. Always test the newest `main`
unless an issue asks you for a specific commit:

```powershell
git pull
cargo build --release
```

## 2. Prepare the caches (once per build)

A first run without caches stutters and uses more memory than a normal run, so a
report from one is misleading. Prepare them first:

```powershell
target\release\scarturtlett.exe shaders <game dir>
target\release\scarturtlett.exe warm --used
```

`shaders` translates the game's shaders (a few minutes, once per change of the
translator). `warm --used` makes the pipelines of earlier sessions ahead of
time; on a first install it has nothing to do yet, so play once for a few
minutes, quit, run it, and only then start the session you report.

## 3. Run a session

```powershell
target\release\scarturtlett.exe play <game exe> --series-s
```

- `--series-s` is the low-memory profile and the one to start with on a card
  with 8 GB or less. Without it the scene is 1440p.
- `--dlss off` if your card has no DLSS, `--no-framegen-ready` to rule frame
  generation out. `scarturtlett play --help` lists every option.
- In the game, **F1** opens the settings menu and **F3** the stats panel
  (frame rate, memory and texture counters).

For a report that others can compare with, do the standard session:

1. Start from a cold PC state: close browsers, launchers and overlays.
2. Load the game and play for **at least 10 minutes** without pausing.
3. Cover three things: walking in a dense area, driving fast across the map,
   and one cutscene or mission start.
4. Before you quit, open F3 and write down the memory figures.

If the session crashes, freezes or shows broken graphics, note **what you were
doing and where** and how long after the start it happened.

## 4. Collect the report

Right after the session, in the repository folder:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\test-report.ps1
```

It writes `scarturtlett-report.md` in `%LOCALAPPDATA%\scarturtlett` with the
commit you built, your Windows build, CPU, RAM, page file, every graphics
adapter with its driver and memory budget, the settings of the F1 menu and the
end of the newest log. It reads nothing in the game's folder and sends nothing.

The full logs are in `%LOCALAPPDATA%\scarturtlett\logs` (`play-<date>-<pid>.log`,
the ten newest are kept). Attach the whole file of the session when it crashed.

## 5. Send it

1. Search the open issues for your symptom first (`is:issue label:defect` plus a
   word of the symptom). The current list is also in
   [`docs/status/issues.md`](status/issues.md).
2. Open a new issue with the **Test report** form and fill every field. Paste
   the content of `scarturtlett-report.md` where the form asks for it.
3. If an existing defect matches what you saw, name its number in the form. Your
   machine is then added to that defect's list of affected hardware.

A session with **no problems is a report too**: choose "Ran without problems".
It is how a card gets into the list of hardware that works.

### What happens to a report

Reports are raw data. A maintainer (usually with an AI agent, see
[`docs/triage.md`](triage.md)) reads each one and either attaches it to the
defect it belongs to or opens a new defect for it, then closes the report with a
link. Fixes are tracked on the defect, not on your report, so follow the defect.

## 6. Check a fix

When a defect you reported is fixed, it gets the label
`status: fixed-unverified` and a comment naming the commit. If your
hardware is in its list:

1. `git pull`, `cargo build --release`, prepare the caches again if the comment
   says the translator changed.
2. Repeat what triggered the defect.
3. Comment on the defect with: the commit you tested, your card, and **fixed**
   or **still happens** (with a new `scarturtlett-report.md` when it still
   happens).

A defect is closed as verified only after a tester with affected hardware says
so, or after 14 days without an answer.

## Useful extras

- **A measured session.** `scarturtlett-bench bench` records memory and frame
  times of a session into a file that two builds can be compared with
  (`README.md`, `docs/perf/method.md`). Attach the `run.jsonl` when you report a
  memory or performance problem and know how to run it.
- **A second opinion on a switch.** An issue may ask you to try a switch:
  `scarturtlett play <game exe> --set VICTORY_NAME=value`. The switches are
  listed in `docs/switches.md`. Say in your comment exactly which you set.
- **DLSS Frame Generation on a card without it.** `play` asks for frame
  generation by default (`--framegen 2`, `--fg-type auto`): DLSS Frame
  Generation where Streamline says the card runs it, else AMD FSR 3 (2x).
  On an RTX 30 or 20 Streamline says no, so FSR 3 is used. MFG Unlocker
  (`github.com/dashdogy/MFG-Unlocker`, a third-party file that is not in this
  repository and that you fetch and trust yourself) changes that answer: copy
  its DLL beside `scarturtlett.exe` under the name `winmm.dll` and start as
  usual; `auto` then takes DLSS Frame Generation, and `--fg-type fsr` still
  picks FSR 3. Seen working once on an RTX 3050 6 GB (2026-12-05, the log
  says "DLSS Frame Generation runs on this card"); not measured. Say in a
  report that it was installed.
- **More log detail.** Only when asked: a build with `--profile diag -p
  scarturtlett --features diagnostics` logs debug lines; `--set
  VICTORY_LOG=debug` turns them on.
