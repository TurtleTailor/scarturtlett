# Provenance

Every file or directory that comes from another project is listed here, with
the repository it came from, the exact commit it was taken at, and its
licence. The row is added in the same commit that brings the code in.

| Path | Origin repository | Commit | Licence |
|---|---|---|---|
| `crates/scarturtlett-{core,formats,game,gpu,hle,loader,pe,pipeline,shader}/` (from `crates/victory-*/`), `apps/scarturtlett/` (from `apps/victory/`), `scripts/`, `tests/fixtures/hle-probe/`, `scarturtlett.example.toml` (from `victory.example.toml`), `docs/ports.md` (from `PORTS.md`), `rustfmt.toml` | https://github.com/slim-shady110/VIctory-Slim_Shady | 7831c73e26143db14c10cc0492aa0fc79d860b40 | GPL-3.0-or-later, as its manifest says; it carries code that came through other forks, with the questions listed below |

The Slim_Shady tree is the whole runtime of this repository. It was first taken
into `imported/slim-shady/` on 2026-12-01 as a separate workspace, and moved to
the root and renamed on 2026-12-02. Its own `docs/` folder and its launcher
scripts were left out of the first import; its `xtask` and `LICENSE` (the same
text as ours) and its workspace files were replaced by ours. Between the import
and the move, 80 commits of fixes and ports were made on it here (their notes
are in `docs/ports.md` and `docs/perf/log/`).

What is ours, not imported: `crates/scarturtlett-metrics`,
`apps/scarturtlett-bench`, `xtask`, `tests/fixtures/fake-layer`, the documents
of `docs/` other than `docs/ports.md`, and the repository rules. The
from-scratch core that this repository first held (`st-*` crates, partial
copies of VIctory-NVIDIA crates under `imported/`) is removed; it is kept by the
git tags `from-scratch-core` and `from-scratch-core-wip`.

Rules:

- Only code under a licence compatible with GPL-3.0-or-later is brought in.
- The commit must exist in the public origin repository, not only in a local
  clone.
- Nothing is copied from the Microsoft GDK or GDKX documentation or headers,
  and no game file is ever brought in.

## What the move changed

The code is otherwise what the commit above holds, apart from the fixes and
ports of `docs/ports.md`. The move itself is these changes:

- Names: packages `victory-*` are `scarturtlett-*`, the command line package
  `victory` is `scarturtlett` (executable `scarturtlett.exe`), `victory_*` crate
  paths are `scarturtlett_*`. The configuration file is `scarturtlett.toml`, the
  menu's settings file `scarturtlett-settings.txt`, the root marker
  `.scarturtlett-root`, the default folder under `%LOCALAPPDATA%` is
  `scarturtlett`, and the window class, the window title, the adapter name and
  the messages that started with "VIctory:" carry the new name. Every `VICTORY_*`
  environment variable keeps its name. Credits to other projects keep theirs.
  What this means for an existing set-up: `%LOCALAPPDATA%\victory` (caches,
  saves, settings) is moved to `%LOCALAPPDATA%\scarturtlett` at the first start
  while the new folder does not exist, with the menu's file renamed in it; and the shader translator's fingerprint changes once, because the source
  of the crate changed, so the shader cache is made again.
- Each Slim-origin crate has its own `[lints]` table in its `Cargo.toml`: the
  workspace table of the origin, plus allowances for lints that the newer
  toolchain (1.100.1 here, 1.98.1 at the origin) reports and that were not
  tidied. A folder `rustfmt.toml` with `disable_all_formatting` keeps `cargo fmt`
  away from each of them (the code is not formatted by rustfmt and a format
  pass would hide what a port changes). The crates of ours use the workspace
  table and are formatted.
- The workspace manifest is merged with ours: the profiles (`dev` dependencies
  at opt-level 2, `release` with thin LTO and line tables, `diag`) are the
  origin's, the dependency versions are the newer of the two, the lockfile
  starts from the origin's pins.
- `docs/asset-policy.md`, named in some messages and comments of the origin, is
  not in this repository; those mention `CONTRIBUTING.md` now.

## The exemption from the policy check, and the debt

`cargo xtask policy` does not read the Slim-origin tree: `crates/scarturtlett-{core,
formats,game,gpu,hle,loader,pe,pipeline,shader}`, `apps/scarturtlett` and
`scripts/` (the list is `EXEMPT_SLIM_ORIGIN` in `xtask/src/policy.rs`, and a test
checks that every entry is a folder of the repository). It was exempted by the
owner's decision on 2026-12-01 (as `imported/slim-shady/`) and the same
exemption now follows the code. Counted on 2026-12-02 with the check's own
rules: 457 findings of a hexadecimal literal that may be title data (shader
translator 251, graphics 117, system API 48, loader 34, command line 7,
formats 4, PE reader 1), 4 mentions of the title's executable name (the command
line), and one binary table (`crates/scarturtlett-formats/src/bcpack-tables.bin`, the
BCPack constants, kept by the maintainer's decision of 2026-11-23). Among them: the
default list of two shader hashes that `play` leaves out
(`VICTORY_LEAVE_OUT`), and the title's name in the comments of
`apps/scarturtlett/src/native_1440p.rs`. `scripts/` is exempt because the
origin's launcher data, `scripts/rt-off-hashes.txt` (a list of title shader
hashes that a test of `scarturtlett-gpu` reads when it is there), belongs there;
the file is not in this repository.

The debt: this tree holds title constants and code that came through several
forks, so it has to be cleaned, and the licences below confirmed, before the
repository is published. New code of ours does not go under the exemption.

## Ported after the import

Everything made from other forks after the import is recorded, with its origin
commit, its licence and what was changed, in `docs/ports.md`. The code of the
origin tree also cites other forks by commit in its comments; `CREDITS.md` lists
them.

## Code that came through other forks

The files of the Slim-origin tree carry attributions to other forks. They are
recorded as the files say them, and nothing more; none was checked against the
other forks. The last column is what the file itself says about a licence.

| Where | What the file says | Licence in the file |
|---|---|---|
| `crates/scarturtlett-loader/src/console_insn.rs` and `console_insn_decode.rs` | "Ported from XCL (github.com/ivall/xcl, GPL-2.0-only)", the instruction decoder unchanged | GPL-2.0-only, see question 1 |
| `crates/scarturtlett-hle/src/modules/bink.rs`, skipping of movies | Written by C-GDev (fork pull request 613), the idea from XCL pull request 1053, as carried in CuteBooty/victory-8gb | none stated |
| `crates/scarturtlett-hle/src/modules/gameinput.rs`, DualSense reading over HID | "from AnyXboxX's VIctory copy" | none stated, and no address |
| `crates/scarturtlett-gpu/src/descriptor/host.rs`, bounding of dynamic raw views | fxceless/victory-fork pull request 1266 by lichenlang89 (`dd5e8c9e`), as carried in CuteBooty/victory-8gb | none stated |
| `crates/scarturtlett-gpu/src/resource.rs`, `texture.rs` (the first level a view of a placed texture shows) | "After victory-amd 4436f8f1" | none stated, and no address |
| `crates/scarturtlett-gpu/src/pipeline/host.rs`, `make.rs` | "After Belobug/VIctory-Belobug-AMD 18e57db8" | none stated in the file |
| `crates/scarturtlett-shader/src/emit/lower.rs`, console threads taken from a group counter | "(fxceless issue #1243, Vice-Tay c125c0c)" | none stated in the file |
| `crates/scarturtlett-formats/src/texture.rs` | follows AMD's address library (Mesa, MIT), notice kept in the file | MIT |
| `crates/scarturtlett-formats/src/xma.rs`, `xma/tables.rs` | follow FFmpeg's WMA Pro decoder | LGPL-2.1-or-later, used under GPL-3.0-or-later |

Many comments of `crates/scarturtlett-gpu`, `crates/scarturtlett-shader` and
`crates/scarturtlett-hle` name a fork and a commit for a port (DexNom/VIctory,
Belobug/VIctory-Belobug-AMD, fxceless/victory-fork, Dathinel/victory-4gb,
crbns/victory-tapin, soldsawn/victory-nvidia-8gb and others); they are listed in
`CREDITS.md`, and the licence of each fork was not read. Comments also cite
issues and pull requests of the original project (Marvisak/VIctory) by number;
those are changes to the original, not to another fork.
