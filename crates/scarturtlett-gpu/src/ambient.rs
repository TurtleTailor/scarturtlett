//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `VICTORY_AMBIENT_ONCE=1`: one bounce of the title's own light, without the
//! stand-in's light coming back to it ([`once`]).
//! `VICTORY_AMBIENT_SETTLE=<ms>[,<jump>]`: the slow mean follows by the clock,
//! not by the frame ([`settle`]). `VICTORY_AMBIENT_MOST=<multiple>`: how many
//! times the estimate the title's own light may keep (4 when unset, [`most`]).
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! That bounds the title's volume of froxels. The veil itself comes another
//! way: marched along rays (`scattering_transmittance_system`:
//! `CS_Gather_Classified_*` write it at 180x102, the two
//! `CS_ReconstructRaymarchClassified*` take it to 360x204), lit by the
//! transparency probes, which without rays are the open sky indoors.
//! `VICTORY_AMBIENT_MARCH=<multiple>` (with `VICTORY_AMBIENT` a number) holds
//! the images those reconstructs read to that multiple of the room's slow mean
//! before either runs ([`clear_march`]). Unset or 0: off, and nothing differs.
//! Ported from Dathinel/victory-4gb (743f9b0, 31780d9; pull request 15): in
//! one interior on a 4 GB card the image's mean was 0.24 in a clean run and
//! 0.67 in a veiled one, the room's mean near 0.29 (inferred, not read), so
//! about 1 was meant to leave a clean run as it is and cut a veiled one to
//! under half: a place to begin measuring, not a measured value.
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves (`CS_ResolveScreenSpace`) take the
//! light seen on screen; the others go to the structures, find nothing, and
//! `CS_RayMiss` gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `VICTORY_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it.

use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
    /// Rebuilds the in-scatter marched along rays from its gathered image
    /// (`CS_ReconstructRaymarchClassified*`): followed before it runs, not
    /// after ([`clear_march`]); only with `VICTORY_AMBIENT_MARCH`.
    March,
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else if has(b"CS_ReconstructRaymarchClassified") {
        Some(Role::March)
    } else {
        None
    }
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME) && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit) && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;
/// Where the reconstructs read the gathered in-scatter (R16G16B16A16_FLOAT,
/// 180x102 on Series S; `Full` reads both, `NoAlpha` the first; the image of
/// that format at 72 is velocity): root parameter and place in its table, in
/// dwords.
pub(crate) const MARCH: [(u8, u32); 2] = [(1, 96), (1, 112)];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_default()))
}

/// Whether a stand-in is on (for the diffuse light or for reflections):
/// set, and the title's rays find nothing.
pub(crate) fn on() -> bool {
    (set() != Set::Off || specular().is_some()) && !crate::pipeline::builder_runs()
}

/// `VICTORY_AMBIENT_SPECULAR=<share>[,<sky>]`: reflections whose rays found
/// nothing take `share` of the estimate along the reflected direction
/// instead of the sky's light; `sky` (0 to 1, 0 if not given) of them stays
/// the title's sky, made no brighter than the estimate. Unset or 0: the
/// title's sky.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    Some(Specular { share, sky })
}

fn specular() -> Option<Specular> {
    static SET: OnceLock<Option<Specular>> = OnceLock::new();
    *SET.get_or_init(|| parse_specular(&std::env::var("VICTORY_AMBIENT_SPECULAR").unwrap_or_default()))
}

/// `VICTORY_AMBIENT_ONCE=1`: the estimate is one bounce of the light the
/// title's own lighting put there, not of the stand-in's too.
///
/// The light the visible surfaces send out (the estimate's source) is that of
/// the frame before, which the stand-in had raised: its own light comes back
/// to it, reflected. With a share `level` of what surfaces send out, and
/// surfaces sending out a share `a` of the light they get (`e` their own),
/// the light settles at `level * e / (1 - level * a)` instead of
/// `level * (a * l + e)`: at 0.8 and walls that send out 0.6, 1.9 times
/// one bounce, more near pale surfaces and lamps (the overexposed rooms).
/// With this switch the raise notes, at the 25 places of each cell that the
/// next keep reads, which share of the light there is the title's own; the
/// keep counts each place's light by that share. Light that is the
/// surface's own (lamps) is counted down as well where the stand-in raised
/// it: shortcut, no albedo to tell the two apart.
fn once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_ONCE").is_some_and(|v| v == "1"))
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// A multiple above 0 from the text of `VICTORY_AMBIENT_MARCH`, else 0 (off).
fn multiple(set: &str) -> f32 {
    set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
}

/// The most the in-scatter marched along rays holds, as a multiple of the
/// room's slow mean (`VICTORY_AMBIENT_MARCH=<multiple>`; unset or 0: what the
/// title has, and nothing here runs). About 1 to begin with: see the module's
/// text. Ported from Dathinel/victory-4gb (743f9b0).
pub(crate) fn march() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| multiple(&std::env::var("VICTORY_AMBIENT_MARCH").unwrap_or_default()))
}

/// What came of a reconstruct program's dispatch, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MarchNote {
    /// A dispatch of a program that reads the gathered in-scatter, asked
    /// while the stand-in is on; `indirect`: through `ExecuteIndirect`.
    Dispatch { indirect: bool },
    /// An image held to the multiple of the room's mean.
    Held,
    /// An image left as the title had it: no mean kept yet, no estimate
    /// (the constant light has none), or one that cannot be clamped.
    Left,
}

static MARCH_SAID: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The log's line about the clamp of the marched in-scatter for the last
/// `secs` seconds; `counts` are dispatches, those of them indirect, images
/// held and images left.
fn march_line(multiple: f32, counts: [u64; 4], secs: f32) -> String {
    let [dispatches, indirect, held, left] = counts;
    format!(
        "stand-in for the marched in-scatter (VICTORY_AMBIENT_MARCH={multiple}), in the last {secs:.0} s: {dispatches} dispatches of \
         CS_ReconstructRaymarchClassified* ({indirect} of them indirect), {held} gathered images held to {multiple} times the room's \
         slow mean, {left} left as the title had them (no mean kept yet, no estimate, or an image that cannot be clamped)"
    )
}

/// Counts what came of a reconstruct dispatch and, every ten seconds, says it.
pub(crate) fn note_march(note: MarchNote) {
    use AtomicOrdering::Relaxed;
    if march() == 0.0 {
        return;
    }
    match note {
        MarchNote::Dispatch { indirect } => {
            MARCH_SAID[0].fetch_add(1, Relaxed);
            if indirect {
                MARCH_SAID[1].fetch_add(1, Relaxed);
            }
        }
        MarchNote::Held => {
            MARCH_SAID[2].fetch_add(1, Relaxed);
        }
        MarchNote::Left => {
            MARCH_SAID[3].fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let counts = [0, 1, 2, 3].map(|i| MARCH_SAID[i].swap(0, Relaxed));
    tracing::info!("{}", march_line(march(), counts, now.duration_since(since).as_secs_f32()));
}

/// The multiple of the estimate the title's own light may keep, from the
/// value of `VICTORY_AMBIENT_MOST`: a number above 0, else none.
fn most_asked(value: Option<&str>) -> Option<f32> {
    value.and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.0)
}

/// How many times the estimate the title's own resolve may keep, as
/// `VICTORY_AMBIENT_MOST` says ([`most_asked`]); `None` when it does not.
fn most_set() -> Option<f32> {
    static SET: OnceLock<Option<f32>> = OnceLock::new();
    *SET.get_or_init(|| most_asked(std::env::var("VICTORY_AMBIENT_MOST").ok().as_deref()))
}

/// What the title's own resolve left (the sky's light where its rays found
/// nothing, and the blocks of other memory the probes held) is bounded by
/// this multiple of the estimate: 4 unless `VICTORY_AMBIENT_MOST=<multiple>`
/// says. A lower bound cuts the sky's light the probes hold indoors without
/// rays (the two forks that have this say a room looked at towards a window
/// goes very bright at 4); a higher one lets more of it into shade. Ported
/// from crbns/victory-tapin and washingtonrbo/ochin-nvidia (whose launcher
/// sets 2); neither measured it apart from its other changes.
fn most() -> f32 {
    most_set().unwrap_or(MOST_DEFAULT)
}

/// What the resolve's leftover is bounded by when `VICTORY_AMBIENT_MOST` is
/// not set (the multiple the shader always had).
const MOST_DEFAULT: f32 = 4.0;

/// Root constants of the passes: the dwords of the host (`words` in [`after`]), the buffer `Set` of the shader.
const WORDS: usize = 13;

/// The way the slow mean of the light around follows the frames, from the
/// value of `VICTORY_AMBIENT_SETTLE=<time constant in ms>[,<jump factor>]`
/// (the jump factor 3 when it is not given or not a number from 0 on; 0:
/// none). `None`: not set, or a time constant that is not above 0.
fn parse_settle(set: &str) -> Option<[f32; 2]> {
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok());
    let ms = parts.next().flatten().filter(|v| v.is_finite() && *v > 0.0)?;
    let jump = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(3.0);
    Some([ms, jump])
}

/// `VICTORY_AMBIENT_SETTLE` ([`parse_settle`]), read once. Unset or 0: the
/// slow mean goes 0.04 of the way at every frame, which is 25 frames: 2 s at
/// 12 frames a second here, 4 to 6 s at 4 to 6 (where the fork that has this
/// switch saw a room too bright or too dark for seconds after a cut or a
/// door, and fog that came or did not come depending on it). Set, it goes the
/// same share of the way in a second whatever the frame rate ([`follow_for`]),
/// and a change by more than the jump factor either way is taken at once, as
/// a new room is. Ported from Dathinel/victory-4gb (62f16b9, pull request 15,
/// itself from avatarmanz/VIctory-7900XTX), measured there together with
/// `VICTORY_AMBIENT_MARCH` ([`march`]).
fn settle() -> Option<[f32; 2]> {
    static SET: OnceLock<Option<[f32; 2]>> = OnceLock::new();
    *SET.get_or_init(|| parse_settle(&std::env::var("VICTORY_AMBIENT_SETTLE").unwrap_or_default()))
}

/// The share of the way the slow mean goes at a keeping that comes `ms`
/// after the last, with `settle` as [`parse_settle`] gives it.
fn follow_for(settle: Option<[f32; 2]>, ms: f32) -> f32 {
    settle.map_or(0.04, |[constant, _]| 1.0 - (-ms.max(0.0) / constant).exp())
}

/// Milliseconds a frame took, from the clock at this keeping and at the last
/// (0: none yet). Its own one when they are the same millisecond; as a frame
/// of 30 at the first, and after a pause of over a second.
fn step_ms(now: u64, last: u64) -> f32 {
    match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    }
}

/// Milliseconds since the last keeping ([`Role::Radiance`], once a frame).
fn frame_ms() -> f32 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    step_ms(now, LAST.swap(now, AtomicOrdering::Relaxed))
}

/// Keepings of the slow mean since the last line ([`ambient_line`]), the
/// milliseconds between them added up, and the share of the way to the new
/// mean they were each given, added up in millionths.
static KEPT_SINCE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The log's line about the two switches that change the stand-in's slow
/// mean and its bound (`VICTORY_AMBIENT_SETTLE`, `VICTORY_AMBIENT_MOST`), for
/// the last `secs` seconds; `None` when neither is set. `kept` are the
/// keepings counted in [`KEPT_SINCE`].
fn ambient_line(settle: Option<[f32; 2]>, most: Option<f32>, kept: [u64; 3], secs: f32) -> Option<String> {
    if settle.is_none() && most.is_none() {
        return None;
    }
    let [keepings, ms, millionths] = kept;
    let n = keepings.max(1) as f64;
    let mut parts = Vec::new();
    if let Some([constant, factor]) = settle {
        let jump = if factor > 0.0 { format!("a change of over {factor} times taken at once") } else { "no jump".to_owned() };
        parts.push(format!(
            "VICTORY_AMBIENT_SETTLE={constant},{factor}: {keepings} keepings of the slow mean, a frame every {} ms, each \
             taking {:.2} of the way to the new mean (0.04 without it), {jump}",
            (ms as f64 / n).round(),
            millionths as f64 / n / 1e6,
        ));
    }
    if let Some(most) = most {
        parts.push(format!(
            "VICTORY_AMBIENT_MOST={most}: what the title's resolve left is held to {most} times the estimate ({MOST_DEFAULT} without it)"
        ));
    }
    Some(format!("stand-in for the indirect light, in the last {secs:.0} s: {}", parts.join("; ")))
}

/// Counts a keeping of the slow mean (`ms` after the last, taking `share` of
/// the way) and, every ten seconds, says what the two switches did.
fn note_kept(ms: f32, share: f32) {
    use AtomicOrdering::Relaxed;
    if settle().is_none() && most_set().is_none() {
        return;
    }
    KEPT_SINCE[0].fetch_add(1, Relaxed);
    KEPT_SINCE[1].fetch_add(ms.max(0.0) as u64, Relaxed);
    KEPT_SINCE[2].fetch_add((share.clamp(0.0, 1.0) * 1e6) as u64, Relaxed);
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if last == 0 {
        LAST.store(now.max(1), Relaxed);
        return;
    }
    if now.saturating_sub(last) < 10_000 {
        return;
    }
    LAST.store(now, Relaxed);
    let kept = [0, 1, 2].map(|i| KEPT_SINCE[i].swap(0, Relaxed));
    if let Some(line) = ambient_line(settle(), most_set(), kept, now.saturating_sub(last) as f32 / 1000.0) {
        tracing::info!("{line}");
    }
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=13, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    float jump;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x; y: written).
#define SHARES (2 * CELLS + 1)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        c /= max(1.0, dot(c, LUMA) / 20.0);
        // Not the stand-in's own light, reflected (`once`).
        float4 share = cells[SHARES + (at.y * CX + at.x) * 25 + y * 5 + x];
        sum += once > 0.0 && share.y > 0.0 ? c * saturate(share.x) : c;
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    // (`jump` > 0, `VICTORY_AMBIENT_SETTLE`: a change of more than that
    // factor either way is followed at once, as a new room is.)
    float a = max(dot(now, LUMA), 1e-5), b = max(dot(was.rgb, LUMA), 1e-5);
    float share = (jump > 0.0 && max(a / b, b / a) > jump) ? 1.0 : follow;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, share) : now, 1.0);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef MARCH
RWTexture2D<float4> marched : register(u0);
// No more than a multiple of the room's light as the last seconds showed it
// (`air` is that multiple here); the hue and the fourth channel stay.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void clear_march(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    marched.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float4 c = marched[at.xy];
    // (NaN or infinity: tested as in `keep`.)
    if (any((asuint(c.rgb) & 0x7f800000u) == 0x7f800000u)) { marched[at.xy] = float4(0.0, 0.0, 0.0, c.a); return; }
    float cap = air * dot(cells[CELLS].rgb, LUMA);
    float has = dot(c.rgb, LUMA);
    if (has > cap) marched[at.xy] = float4(c.rgb * (cap / has), c.a);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * open;
    float3 was = unpack(light[p]);
    // Magenta/violet garbage the probes' memory held (green far under red and
    // blue): dropped, as VIctory-Belobug-AMD does (ambient.rs, "Filter magenta
    // garbage probes"). Seen on an RTX 5080 as a purple-blue glow on a lit
    // sheet of paper in the prison cell; not an AMD-only fault.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    // And the bluer kind of it (blue over 2.5x green and over red): left as
    // a faint violet by the line above. The sky's light keeps green above
    // 0.4x blue, sunsets keep blue low, so neither is touched.
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    float3 now = max(was, found);
    light[p] = pack(now);
    if (once > 0.0) {
        // At the places the next keep reads, the share of the light that is
        // the title's own.
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
            cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, 1.0, 0.0, 0.0);
        }
    }
}
#endif
"#;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;
/// Views of the images the march clamp writes, a ring.
/// shortcut: a view must last until its list has run, and nothing here waits
/// for that: the ring is only long. The clamp takes up to 8 a frame, so 4,096
/// come round after about 500 frames; upgrade to slots retired by the list's
/// fence if lists are ever held that long (found by the review of
/// Dathinel/victory-4gb's pull request 15).
const MARCH_VIEWS: u32 = 4096;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// The clamp of the marched in-scatter (`VICTORY_AMBIENT_MARCH`) and the
    /// heap of the views it writes through: made only with the switch on, and
    /// apart, so that a failure here leaves the stand-in itself standing.
    march: Option<(ID3D12PipelineState, ID3D12DescriptorHeap)>,
    /// The size of a view in that heap, and the ring's next slot.
    step: u32,
    next: std::sync::atomic::AtomicU32,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let march = (march() > 0.0)
        .then(|| -> windows::core::Result<_> {
            let clamp = pipeline("MARCH", s!("clear_march"))?;
            // SAFETY: plain heap creation.
            let views = unsafe {
                device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: MARCH_VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?
            };
            Ok((clamp, views))
        })
        .and_then(|made| made.inspect_err(|e| tracing::warn!(error = %e, "no clamp of the marched in-scatter")).ok());
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        march,
        // SAFETY: a plain query.
        step: unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) },
        next: std::sync::atomic::AtomicU32::new(0),
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes))
            .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
            .ok()
    })
    .as_ref()
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { crate::barstat::rb(list, &[barrier]) };
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's but for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and "not ready", which is
    /// three things told apart below (the line has always said "before a
    /// frame's light was kept" for all three).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    /// Of `not_ready`: before the first keeping of a frame's light
    /// (`KEPT`), with the rays' image or the picture's depth not found in
    /// the program's tables, and with another kind of image than expected.
    not_kept: AtomicU64,
    no_tables: AtomicU64,
    other_image: AtomicU64,
    /// Of `ran`: the picture's depth was found by `VICTORY_AMBIENT_SPECULAR_SCAN`.
    scanned: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    not_kept: AtomicU64::new(0),
    no_tables: AtomicU64::new(0),
    other_image: AtomicU64::new(0),
    scanned: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    /// Before the first keeping of a frame's light (`after`).
    NotKept,
    /// The rays' image or the picture's depth was not found in the program's tables.
    NoTables,
    /// The tables hold another kind of image than the stand-in takes.
    OtherImage,
    /// The picture's depth was found in the frame's table by
    /// `VICTORY_AMBIENT_SPECULAR_SCAN`, at a place the program does not read.
    Scanned,
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotKept => {
            s.not_ready.fetch_add(1, Relaxed);
            s.not_kept.fetch_add(1, Relaxed);
        }
        MissNote::NoTables => {
            s.not_ready.fetch_add(1, Relaxed);
            s.no_tables.fetch_add(1, Relaxed);
        }
        MissNote::OtherImage => {
            s.not_ready.fetch_add(1, Relaxed);
            s.other_image.fetch_add(1, Relaxed);
        }
        MissNote::Scanned => {
            s.scanned.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
    tracing::info!(
        "{}",
        miss_line(
            (share, sky),
            now.duration_since(since).as_secs_f32(),
            [s.frames.swap(0, Relaxed), s.ran.swap(0, Relaxed), s.water.swap(0, Relaxed), s.not_ready.swap(0, Relaxed)],
            &if named.is_empty() { "none".to_owned() } else { named.join(", ") },
            [s.not_kept.swap(0, Relaxed), s.no_tables.swap(0, Relaxed), s.other_image.swap(0, Relaxed)],
            specular_scan().then(|| s.scanned.swap(0, Relaxed)),
        )
    );
}

/// The line every ten seconds about the stand-in for reflections:
/// `counts` are frames, dispatches followed, left as they were for water or
/// the alpha layer, and left as they were "not ready"; `why` splits the last
/// into before a frame's light was kept, the rays' image or the depth not
/// found in the program's tables, and another image; `scanned` (with
/// `VICTORY_AMBIENT_SPECULAR_SCAN` on) says in how many of the dispatches
/// followed the depth came from a scan of the frame's table. Without the scan
/// the line is as it always was, with the split added in brackets.
fn miss_line(
    (share, sky): (f32, f32),
    secs: f32,
    [frames, ran, water, not_ready]: [u64; 4],
    surfaces: &str,
    [not_kept, no_tables, other_image]: [u64; 3],
    scanned: Option<u64>,
) -> String {
    let mut line = format!(
        "a stand-in for reflections (VICTORY_AMBIENT_SPECULAR={share},{sky}) in the last {secs:.0} s: \
         {frames} frames, {ran} dispatches of CS_RayMiss followed (surfaces: {surfaces}), each by an estimate along \
         the reflected direction put in right after it (before CS_ResolveScreenSpace); {water} of water or the alpha layer \
         and {not_ready} before a frame's light was kept left as the title had them \
         (of those {not_kept} before the first keeping, {no_tables} with the rays' image or the picture's depth not found in \
         the program's tables, {other_image} with another image than expected)"
    );
    if let Some(scanned) = scanned {
        line.push_str(&format!(
            "; {scanned} of the dispatches followed found the picture's depth in the frame's table at a place the program does not read \
             (VICTORY_AMBIENT_SPECULAR_SCAN=1)"
        ));
    }
    line
}

/// `VICTORY_AMBIENT_SPECULAR_SCAN=1`: when the miss program's own places hold
/// no depth of the picture (the usual one a 1x1 texture, as the title's miss
/// variants of the cell, corridor and rooms of this PC's logs have it), the
/// depth is looked for in the frame's table of the same root parameter, at
/// the places the program does not read ([`picture_depth`]). Off unless set.
/// Ported from readmet3xt-lab/foxhound pre.5 (draw.rs), which does this
/// always; it says it was needed in the opening's cutscenes ("no stand-in
/// for 80 s", run loops1).
pub(crate) fn specular_scan() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_SPECULAR_SCAN").is_some_and(|v| v == "1"))
}

/// Of the places of the frame's table whose texture is a 2D one of twice the
/// rays' image's size (`places`: the place in dwords and the DXGI format, in
/// the order of the table), the one taken for the picture's depth: the first
/// depth plane of a depth-stencil target (`R32G8X24_TYPELESS`,
/// `D32_FLOAT_S8X24_UINT`), else the first plain 32-bit depth (`R32_TYPELESS`,
/// `D32_FLOAT`); `None` if there is neither. The stencil planes of the same
/// targets are left out by the caller, which can tell them by their views.
pub(crate) fn picture_depth(places: impl IntoIterator<Item = (u32, i32)>) -> Option<u32> {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
    };
    let mut plain = None;
    for (place, format) in places {
        if format == DXGI_FORMAT_R32G8X24_TYPELESS.0 || format == DXGI_FORMAT_D32_FLOAT_S8X24_UINT.0 {
            return Some(place);
        }
        if plain.is_none() && (format == DXGI_FORMAT_R32_TYPELESS.0 || format == DXGI_FORMAT_D32_FLOAT.0) {
            plain = Some(place);
        }
    }
    plain
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    // (Before its program, not after: `clear_march`.)
    if role == Role::March {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let (level, constant) = match (role, set(), specular()) {
        (Role::Miss, _, Some(s)) => (s.share, s.sky),
        (Role::Miss, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    let estimate = role == Role::Miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Ordering::Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotKept);
        }
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 5 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    // How far the slow mean goes at a keeping, and the jump after which it
    // goes all the way (the mean alone reads these two): 0.04 and none
    // unless `VICTORY_AMBIENT_SETTLE` says, then by the clock.
    let ms = if role == Role::Radiance && settle().is_some() { frame_ms() } else { 0.0 };
    let follow = follow_for(settle(), ms);
    words[8] = follow.to_bits();
    words[9] = most().to_bits();
    words[10] = air().to_bits();
    words[11] = if once() { 1.0f32 } else { 0.0 }.to_bits();
    words[12] = settle().map_or(0.0, |[_, jump]| jump).to_bits();
    if role == Role::Radiance {
        note_kept(ms, follow);
    }
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air => run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2)),
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 45, 1);
                }
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame.
                run(&pass.place, 8, 9, 1);
                run(&pass.gather, 20, 45, 1);
                run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            // (Returned above.)
            Role::March => {}
        }
    }
    true
}

/// Holds `image` (the gathered in-scatter a reconstruct is about to read: to
/// unordered access, clamped, back) to [`march`] times the slow mean's
/// luminance, hue kept. Sets the list's view heap, root signature and
/// pipeline, which the caller must have set again before its own dispatch;
/// false if it recorded nothing. After Dathinel/victory-4gb's (743f9b0).
pub(crate) fn clear_march(list: &HostList, image: crate::object::This) -> bool {
    use std::sync::atomic::Ordering;
    let (Some(pass), Some(host)) = (pass(), host()) else {
        return false;
    };
    let Some((clamp, views)) = &pass.march else {
        return false;
    };
    // (The slow mean: none with the constant, none before a keeping.)
    if !matches!(set(), Set::Estimate(_)) || !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(texture) = crate::resource::host_resource(image) else {
        return false;
    };
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    // (R16G16B16A16_FLOAT.)
    if d.Format.0 != 10
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(format = d.Format.0, flags = d.Flags.0, width = d.Width, "marched in-scatter: an image that cannot be clamped");
        });
        return false;
    }
    let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: d.Format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    const WRITTEN: u32 = D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32;
    const READ: u32 =
        (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0) as u32;
    crate::list::ensure_state(list, image, WRITTEN);
    list.keep(texture);
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let slot = pass.next.fetch_add(1, Ordering::Relaxed) % MARCH_VIEWS;
    // Only the multiple is read (as `air`, the eleventh word).
    let mut words = [0u32; WORDS];
    words[10] = march().to_bits();
    let l = &list.list;
    // (The title's gathers before it wrote the image through other views.)
    uav_barrier(l);
    // SAFETY: an open list; a slot of our heap; a live texture the list
    // keeps, in the unordered-access state; buffers the list keeps.
    unsafe {
        let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + (slot * pass.step) as usize,
        };
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: views.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(slot * pass.step),
        };
        host.device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, Some(&view), cpu);
        l.SetDescriptorHeaps(&[Some(views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(2, gpu);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(clamp);
        l.Dispatch((d.Width as u32).div_ceil(8), d.Height.div_ceil(8), 1);
    }
    uav_barrier(l);
    crate::list::ensure_state(list, image, READ);
    static TOLD: Mutex<u32> = Mutex::new(0);
    let mut said = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if *said < 4 {
        *said += 1;
        tracing::info!(width = d.Width, height = d.Height, most = march(), "the marched in-scatter is held to the light of the room");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn specular_settings() {
        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("off"), None);
        assert_eq!(parse_specular("1"), Some(Specular { share: 1.0, sky: 0.0 }));
        assert_eq!(parse_specular("0.6, 0.25"), Some(Specular { share: 0.6, sky: 0.25 }));
        assert_eq!(parse_specular("0.6,7"), Some(Specular { share: 0.6, sky: 1.0 }));
        assert_eq!(parse_specular("0.6,x"), Some(Specular { share: 0.6, sky: 0.0 }));
    }

    /// `VICTORY_AMBIENT_MOST` is a multiple above 0; anything else leaves
    /// the 4 the shader always had.
    #[test]
    fn the_bound_of_the_titles_leftover_is_4_unless_asked() {
        assert_eq!(most_asked(None), None);
        for other in ["", "0", "-1", "x", "nan", "inf", "2x"] {
            assert_eq!(most_asked(Some(other)), None, "{other:?}");
        }
        assert_eq!(most_asked(Some("2")), Some(2.0));
        assert_eq!(most_asked(Some(" 1.5 ")), Some(1.5));
        assert_eq!(MOST_DEFAULT, 4.0);
    }

    /// The scan of the frame's table (`VICTORY_AMBIENT_SPECULAR_SCAN`) takes a depth-stencil target's
    /// depth plane before any plain 32-bit depth, whatever their order, and nothing else.
    #[test]
    fn the_picture_depth_of_the_frames_table_prefers_a_depth_stencil_plane() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
        };
        let f = |formats: &[(u32, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT)]| {
            picture_depth(formats.iter().map(|&(place, format)| (place, format.0)))
        };
        assert_eq!(f(&[]), None);
        // Colour images, 16-bit depths and R32_FLOAT (a half-size depth the rays' image is not twice of) are not it.
        assert_eq!(f(&[(8, DXGI_FORMAT_R16_TYPELESS), (16, DXGI_FORMAT_R32_FLOAT)]), None);
        assert_eq!(f(&[(8, DXGI_FORMAT_R32_TYPELESS)]), Some(8));
        assert_eq!(f(&[(8, DXGI_FORMAT_D32_FLOAT), (16, DXGI_FORMAT_R32_TYPELESS)]), Some(8), "the first plain one");
        assert_eq!(f(&[(8, DXGI_FORMAT_R32_TYPELESS), (752, DXGI_FORMAT_R32G8X24_TYPELESS)]), Some(752), "the depth-stencil plane first");
        assert_eq!(f(&[(8, DXGI_FORMAT_D32_FLOAT), (24, DXGI_FORMAT_D32_FLOAT_S8X24_UINT), (32, DXGI_FORMAT_R32G8X24_TYPELESS)]), Some(24));
    }

    /// The line of the stand-in for reflections says what it always said, with the split of its "not ready"
    /// added in brackets (readers of the old line take its figures from the same places), and the scan only
    /// when the scan is on.
    #[test]
    fn the_line_about_the_reflections_stand_in_splits_not_ready_and_says_the_scan_only_when_on() {
        let off = miss_line((1.0, 0.0), 10.0, [8, 6, 120, 118], "opaque", [2, 114, 2], None);
        assert_eq!(
            off,
            "a stand-in for reflections (VICTORY_AMBIENT_SPECULAR=1,0) in the last 10 s: 8 frames, 6 dispatches of CS_RayMiss \
             followed (surfaces: opaque), each by an estimate along the reflected direction put in right after it (before \
             CS_ResolveScreenSpace); 120 of water or the alpha layer and 118 before a frame's light was kept left as the \
             title had them (of those 2 before the first keeping, 114 with the rays' image or the picture's depth not found \
             in the program's tables, 2 with another image than expected)"
        );
        let on = miss_line((1.0, 0.0), 10.0, [8, 6, 120, 118], "opaque", [2, 114, 2], Some(5));
        assert!(on.starts_with(&off), "{on}");
        assert!(on.ends_with("; 5 of the dispatches followed found the picture's depth in the frame's table at a place the program does not read (VICTORY_AMBIENT_SPECULAR_SCAN=1)"), "{on}");
    }

    /// `VICTORY_AMBIENT_MARCH` is a multiple above 0; anything else is off (0), and off is what the layer had.
    #[test]
    fn the_march_clamp_is_off_unless_a_multiple_above_0_is_asked() {
        for other in ["", "0", "-1", "x", "nan", "inf", "3x", "off"] {
            assert_eq!(multiple(other), 0.0, "{other:?}");
        }
        assert_eq!(multiple("3"), 3.0);
        assert_eq!(multiple(" 1.5 "), 1.5);
        assert_eq!(multiple("0.25"), 0.25);
    }

    #[test]
    fn the_line_about_the_march_clamp_says_what_it_did() {
        let said = march_line(3.0, [200, 40, 380, 20], 10.0);
        assert_eq!(
            said,
            "stand-in for the marched in-scatter (VICTORY_AMBIENT_MARCH=3), in the last 10 s: 200 dispatches of \
             CS_ReconstructRaymarchClassified* (40 of them indirect), 380 gathered images held to 3 times the room's \
             slow mean, 20 left as the title had them (no mean kept yet, no estimate, or an image that cannot be clamped)"
        );
        assert!(march_line(1.5, [0; 4], 9.6).contains("VICTORY_AMBIENT_MARCH=1.5), in the last 10 s: 0 dispatches"));
    }

    #[test]
    fn the_slow_mean_settles_by_the_clock_only_when_asked() {
        assert_eq!(parse_settle(""), None);
        assert_eq!(parse_settle("0"), None);
        assert_eq!(parse_settle("-5"), None);
        assert_eq!(parse_settle("nan"), None);
        assert_eq!(parse_settle("inf"), None);
        assert_eq!(parse_settle("x,3"), None);
        assert_eq!(parse_settle("250"), Some([250.0, 3.0]));
        assert_eq!(parse_settle(" 250 , 2.5 "), Some([250.0, 2.5]));
        assert_eq!(parse_settle("250, 0"), Some([250.0, 0.0]), "no jump");
        assert_eq!(parse_settle("250,x"), Some([250.0, 3.0]));
        assert_eq!(parse_settle("250,-1"), Some([250.0, 3.0]));
    }

    /// Unset: 0.04 of the way at every frame, whatever its length. Set: the
    /// same share of the way in the same time, whatever the frame rate.
    #[test]
    fn the_share_the_slow_mean_takes_is_per_frame_or_per_second() {
        for ms in [1.0, 16.7, 83.0, 250.0] {
            assert_eq!(follow_for(None, ms), 0.04, "{ms} ms");
        }
        let set = Some([250.0, 3.0]);
        assert!((follow_for(set, 250.0) - (1.0 - (-1.0f32).exp())).abs() < 1e-6, "one time constant: 63 %");
        assert!(follow_for(set, 0.0).abs() < 1e-6);
        assert!(follow_for(set, 1e9) <= 1.0);
        // Two frames of 40 ms and one of 80 ms leave the same of the old mean.
        let kept = |ms| 1.0 - follow_for(set, ms);
        assert!((kept(40.0) * kept(40.0) - kept(80.0)).abs() < 1e-5);
        // At 12 frames a second a frame takes a quarter of the way, not 0.04.
        let at_12 = follow_for(set, 1000.0 / 12.0);
        assert!((at_12 - 0.2834).abs() < 1e-3, "{at_12}");
    }

    #[test]
    fn a_frame_is_its_own_milliseconds_at_least_one_and_at_most_a_second() {
        assert_eq!(step_ms(5000, 0), 33.0, "the first");
        assert_eq!(step_ms(1000, 980), 20.0);
        assert_eq!(step_ms(1000, 1000), 1.0, "the same millisecond");
        assert_eq!(step_ms(3001, 1000), 33.0, "after a pause of over a second");
        assert_eq!(step_ms(2000, 1000), 1000.0, "a second is still a frame");
    }

    #[test]
    fn the_line_about_the_slow_mean_and_its_bound_says_what_they_did() {
        assert_eq!(ambient_line(None, None, [10, 830, 2_800_000], 10.0), None, "nothing set: no line");
        // 10 keepings 83 ms apart, each taking 0.28 of the way.
        let kept = [10, 830, 2_800_000];
        assert_eq!(
            ambient_line(Some([250.0, 3.0]), None, kept, 10.0).as_deref(),
            Some(
                "stand-in for the indirect light, in the last 10 s: VICTORY_AMBIENT_SETTLE=250,3: 10 keepings of the slow mean, \
                 a frame every 83 ms, each taking 0.28 of the way to the new mean (0.04 without it), a change of over 3 times \
                 taken at once"
            )
        );
        assert_eq!(
            ambient_line(None, Some(2.0), kept, 10.0).as_deref(),
            Some(
                "stand-in for the indirect light, in the last 10 s: VICTORY_AMBIENT_MOST=2: what the title's resolve left is \
                 held to 2 times the estimate (4 without it)"
            )
        );
        let both = ambient_line(Some([250.0, 0.0]), Some(2.5), [0, 0, 0], 10.0).expect("both set");
        assert!(both.contains("VICTORY_AMBIENT_SETTLE=250,0: 0 keepings"), "{both}");
        assert!(both.contains("no jump"), "{both}");
        assert!(both.contains("; VICTORY_AMBIENT_MOST=2.5: "), "{both}");
    }

    /// The shader and the host agree on how many root constants there are:
    /// the root signature, the buffer's fields, and the words the host sets.
    #[test]
    fn the_shader_and_the_host_count_the_same_root_constants() {
        assert!(SOURCE.contains(&format!("RootConstants(num32BitConstants={WORDS}, b0)")), "the root signature");
        let start = SOURCE.find("cbuffer Set : register(b0) {").expect("the buffer");
        let end = start + SOURCE[start..].find("};").expect("its end");
        let fields = SOURCE[start..end].matches(';').count();
        assert_eq!(fields, WORDS, "the fields of the buffer");
    }

    /// Every program of the stand-in compiles with the system's compiler
    /// (no card needed, unlike `the_passes_build`).
    #[test]
    fn every_program_of_the_stand_in_compiles() {
        use windows::core::s;
        for (part, entry) in [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
            ("REFLECT", s!("reflect_light")),
            ("MARCH", s!("clear_march")),
        ] {
            crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("{part}: {e}"));
        }
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"CS_TemporalResolve"), None);
        assert_eq!(role(b"..CS_RayMiss_de6b91a6_Wrapped.."), Some(Role::Miss));
        assert_eq!(role(b"..CS_RayMiss_Volumetrics_3c5d8c00_Wrapped.."), None);
        assert_eq!(role(b"..CS_ScreenProbe_RayMiss_80a88544_Wrapped.."), None);
        // The reconstructs of the in-scatter marched along rays, not the program that makes the image they read.
        assert_eq!(role(b"..CS_ReconstructRaymarchClassifiedFull_2d384eab_Wrapped.."), Some(Role::March));
        assert_eq!(role(b"CS_ReconstructRaymarchClassifiedNoAlpha_2d384eab"), Some(Role::March));
        assert_eq!(role(b"CS_ReconstructRaymarch_High_66f3d2a0"), None);
        assert_eq!(role(b"CS_Gather_Classified_Full_1a2b3c4d"), None);
    }

    /// The keep and raise as they act on the light, frame after frame, for
    /// surfaces that send out `a` of the light they get and the title's own
    /// light `title` on each (`VICTORY_AMBIENT_ONCE`'s model): the light it
    /// settles at on each surface.
    fn settle(level: f32, a: f32, title: &[f32], once: bool) -> Vec<f32> {
        let mut light = title.to_vec();
        let mut share = vec![1.0f32; title.len()];
        for _ in 0..500 {
            // Keep: what the surfaces sent out (the frame before), counted by
            // the share of the title's own light there with `once`.
            let sent: f32 = light
                .iter()
                .zip(&share)
                .map(|(l, s)| a * l * if once { *s } else { 1.0 })
                .sum::<f32>()
                / title.len() as f32;
            // Raise: never below the title's own light.
            for (i, t) in title.iter().enumerate() {
                light[i] = t.max(level * sent);
                share[i] = t / light[i].max(1e-6);
            }
        }
        light
    }

    /// Without it the stand-in's own light comes back to it: a lit wall and a
    /// dark one settle at `level a t / 2 / (1 - level a / 2)` on the dark one,
    /// a third more than one bounce at walls that send out 0.6, three
    /// quarters more at 0.9. With it, one bounce of the title's light.
    #[test]
    fn once_is_one_bounce_of_the_titles_light() {
        for a in [0.6f32, 0.9] {
            let one_bounce = 0.8 * a * 1.0 / 2.0;
            let fed = settle(0.8, a, &[1.0, 0.0], false)[1];
            let once = settle(0.8, a, &[1.0, 0.0], true)[1];
            assert!(
                (fed - one_bounce / (1.0 - 0.8 * a / 2.0)).abs() < 1e-4,
                "a={a}: fed back {fed}"
            );
            assert!((once - one_bounce).abs() < 1e-4, "a={a}: once {once}");
            assert!(fed > 1.3 * once);
        }
        // Where the title's light is above the estimate nothing changes.
        assert_eq!(settle(0.8, 0.6, &[1.0, 1.0], true), vec![1.0, 1.0]);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        let pass = make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
        // Run with `VICTORY_AMBIENT_MARCH=3` in the environment, the clamp is made too, with its views.
        assert_eq!(pass.march.is_some(), march() > 0.0, "the clamp of the marched in-scatter is made with its switch only");
    }
}
