# Credits

scarturtlett is the runtime of VIctory-Slim_Shady, renamed and carried on, plus
measurement tooling of its own. It stands on a family of open source projects
and forks; the code of each comes with its comments and its commit hashes, and
`PROVENANCE.md` and `docs/ports.md` record what came from where. Thank you to
everyone who built them.

## Projects this work builds on

| Project | Role here |
|---|---|
| [slim-shady110/VIctory-Slim_Shady](https://github.com/slim-shady110/VIctory-Slim_Shady) | The base of the runtime. `crates/scarturtlett-*`, `apps/scarturtlett`, `scripts/` and the fixture `tests/fixtures/hle-probe` are its tree at commit `7831c73e26143db14c10cc0492aa0fc79d860b40`, renamed, with the fixes and ports made here after the import. Also the fixed performance reference of `docs/perf/`. |
| [Marvisak/VIctory](https://github.com/Marvisak/VIctory) | The original project and upstream of the family: the loader, the runtime services, the Direct3D 12 back end and the shader recompiler are its work and its contributors'. Its public issues and pull requests are the source of many of the measurements and ideas cited in the comments. |
| [trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA) | NVIDIA-focused fork, licensed under the GPL, and the source of the ports listed in `docs/ports.md` (process memory lines, render targets on physical pages, page-pool windows and others). |
| [fxceless/victory-fork](https://github.com/fxceless/victory-fork) | Related fork. Ports credited in the comments: thin link-time optimisation (pull request 1117), core affinity (`cores.rs`), alias marks, the pool and block rules and others. |
| DexNom/VIctory | Fork named by many comments of the shader translator and the graphics crate (cube LOD, BVH walks, thread dimensions, external memory, the FidelityFX module, 1440p output). |
| Belobug/VIctory-Belobug-AMD | Fork named by many comments of the graphics crate (ambient light, descriptors, texture uploads, pool rules, submission). Its author is called beloooo in some of them. |
| Dathinel/victory-4gb | Fork named for the ambient-light work and the draw switch (pull request 15). |
| crbns/victory-tapin, washingtonrbo/ochin-nvidia | Forks named for the residency priority, the ambient light and the skip list. |
| soldsawn/victory-nvidia-8gb | Fork named for the alias marks and the storage default. |
| skornuta/victory-memory-stack | Fork named for the allocator trim of `host/trim.rs`. |
| avatarmanz/VIctory-7900XTX | Fork named for one ambient-light result. |
| PalmVIDev | Named for a write-run fix in `shadow.rs` (commit `e0b70476`). |
| [readmet3xt-lab/foxhound](https://github.com/readmet3xt-lab/foxhound) | Related project; the runtime's launcher behaviour and some draw rules follow it (comments of `play.rs`, `ambient.rs`, `draw.rs`). |
| C-GDev, CuteBooty/victory-8gb | The movie skip in `crates/scarturtlett-hle/src/modules/bink.rs` is credited in its header to C-GDev (fork pull request 613) as carried in CuteBooty/victory-8gb, and the idea to XCL pull request 1053. The bounding of dynamic raw views in `crates/scarturtlett-gpu/src/descriptor/host.rs` is credited to fxceless/victory-fork pull request 1266 by lichenlang89, also as carried in CuteBooty/victory-8gb. Licence not stated in either file; see `PROVENANCE.md`. |
| AnyXboxX's VIctory copy | Named in `crates/scarturtlett-hle/src/modules/gameinput.rs` as the source of the DualSense reading over HID. No address or licence recorded. |
| victory-amd (commit `4436f8f1`) | Named in comments of `crates/scarturtlett-gpu/src/resource.rs` and `texture.rs` ("after victory-amd 4436f8f1"). No address or licence recorded. |
| Vice-Tay (commit `c125c0c`, fxceless issue 1243) | Credited in `crates/scarturtlett-shader/src/emit/lower.rs` for console threads taken from a group counter. |
| [ivall/xcl](https://github.com/ivall/xcl) (named GPL-2.0-only by the headers) | `crates/scarturtlett-loader/src/console_insn.rs` and `console_insn_decode.rs` are ported from it, the instruction decoder unchanged. The licence question this raises is open: see `PROVENANCE.md`. |
| [Mesa](https://gitlab.freedesktop.org/mesa/mesa) and AMD's address library (`src/amd/addrlib`, MIT) | The texture layout code in `crates/scarturtlett-formats` follows addrlib; its copyright notice is kept in the file. |
| [FFmpeg](https://ffmpeg.org) (LGPL-2.1-or-later) | The XMA2 frame decoder and its code tables in `crates/scarturtlett-formats` follow FFmpeg's WMA Pro decoder, used under GPL-3.0-or-later. |
| [opus-pure](https://github.com/stephenberry/opus-pure) (crates.io, BSD-3-Clause by its manifest) | Opus decoding of the audio code in `crates/scarturtlett-hle`; used as a dependency, not copied. |

## Forks measured

The measurement tooling is built to work with any fork of the family. The
forks measured for the baseline in `docs/perf/` are credited to their authors:

| Fork | Role in the baseline |
|---|---|
| [VIctory-Slim_Shady](https://github.com/slim-shady110/VIctory-Slim_Shady) | measured; the fixed reference |
| [VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA) | measured, from its tree |
| [VIctory-LITE](https://github.com/vix0e0e/VIctory-LITE) | measured |
| SmokinDoinkV1 | measured; a source release built on VIctory. No public link was recorded when the baseline was taken: it is to be added here when known. |

## Licensing

scarturtlett is licensed under GPL-3.0-or-later (see `LICENSE`). Code that comes
from other GPL projects keeps its origin recorded in `PROVENANCE.md`.
