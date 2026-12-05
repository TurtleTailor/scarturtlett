//! Render, depth and unordered-access textures on the title's physical pages
//! (`VICTORY_ALIAS_TARGETS=1`; unset or `0`: off, every such texture is a
//! committed one, as before). `2` and `3` are for finding out which of the rules
//! below matters when a picture shows something (`Mode`): `2` is `1` without the
//! discard, `3` is what the origin fork did (the barrier alone, the tiles shared
//! for good).
//!
//! The console fits the transient targets of a frame in one pool of physical
//! pages by showing the same page at several addresses (`XMemMapPhysicalPages`):
//! targets whose lives do not overlap share memory. A host texture made for each
//! address holds every one of them at once (the origin fork measured 710 MiB of
//! the title become 1.5 to 3.1 GiB). Here a target that stands on such pages is a
//! *reserved* texture, and each of its 64 KiB tiles is mapped onto the host
//! memory that stands for the pool page it shows ([`store`]): chunks of 16 MiB
//! keyed by the section the title made for the pages and the page's place in it.
//! Two targets on one page share the host memory too. A chunk goes when the
//! title frees its pages ([`pages_freed`], [`section_gone`]).
//!
//! What the origin fork left undone, and this does (the artifacts it left on a
//! card with this on were blocks around the bright parts of the picture):
//!
//! - **Initialisation.** A reserved texture that takes pages over from another
//!   is made live by an aliasing barrier, and Direct3D 12 then wants it
//!   initialised (discard, clear or a full copy) before it is drawn to or read.
//!   The fork recorded the barrier only. [`owner::recipe`]: barrier, transition,
//!   discard; a copy into the target needs no discard; a read gets no barrier.
//! - **Lives that overlap.** The host's targets are alive for as long as their
//!   title textures are; the console's were alive for the passes that used
//!   them. A target that is *read* after another wrote its pages (the title
//!   expects something that is no longer there) is not transient: it is given
//!   memory of its own, the committed texture's behaviour ([`owner`],
//!   [`Target::demote`]). A target the title remaps under (the pages its
//!   address shows change) is given the same, since its tiles stand on pages
//!   that are another target's now ([`remapped`]).
//! - **Tiles.** [`plan`] maps every tile of the texture exactly once or refuses
//!   the layout (the fork guessed where the packed tail of a later array slice
//!   lies and could leave tiles unmapped: a write to such a tile is lost, a
//!   read of it gives zeros), and every refusal is counted by its reason.
//!
//! What the layout means. A reserved texture has the card's own tile layout
//! (64 KiB tiles of a shape of its own), the console's pages hold the console's
//! swizzle. Tile `i` of the host texture is *placed* on page `i` of the target;
//! that is exact for what the memory costs and for which targets share, not for
//! what the bytes mean: two targets of different shapes on one page read each
//! other's bytes as noise, and on the console too (the title never does that on
//! purpose, so it never reads what another target wrote). The host cannot carry
//! contents between targets by memory, so nothing here tries: a use that would
//! need it is a stale read, and costs the reader its sharing.
//!
//! Restated from the origin fork's `alias_rt.rs` and from this repository's
//! clean-room foundation (`PORTS.md`).

pub(crate) mod gpu;
pub(crate) mod owner;
pub(crate) mod plan;
pub(crate) mod store;

use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) use gpu::{
    Ask, Target, Tracker, aliasing_barrier, allocated_bytes, line, pages_freed, record, remapped, resolve,
    section_gone, try_create, used,
};
pub(crate) use owner::Touch;

/// The size of a tile of a reserved texture, which is the size of a page of the
/// title's pool.
pub(crate) const TILE_BYTES: u64 = 64 << 10;
/// The tiles of one chunk of the card's memory.
pub(crate) const CHUNK_TILES: u32 = 256;
/// The size of one chunk: 16 MiB.
pub(crate) const CHUNK_BYTES: u64 = CHUNK_TILES as u64 * TILE_BYTES;
/// The tiles of one heap of overflow tiles.
pub(crate) const OVERFLOW_CHUNK_TILES: u32 = 64;
/// The size of one heap of overflow tiles: 4 MiB.
pub(crate) const OVERFLOW_CHUNK_BYTES: u64 = OVERFLOW_CHUNK_TILES as u64 * TILE_BYTES;
/// The most tiles a host texture may have beyond the pages the title shows for it
/// (the host's layout pads where the console's does not).
pub(crate) const MAX_OVERFLOW_TILES: u32 = 32;
/// The largest section whose pages are taken: a bigger one is a streaming pool,
/// not a pool of targets.
pub(crate) const MAX_SECTION_BYTES: u64 = 2 << 30;

/// What `VICTORY_ALIAS_TARGETS` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Unset or `0`: every target is a committed texture, as before.
    Off,
    /// `1`: targets on physical pages, with the discard after a take-over and
    /// the stale-read and remap rules.
    Full,
    /// `2`: as `1` without the discard (the aliasing barrier alone), to tell
    /// whether the discard matters.
    NoDiscard,
    /// `3`: as the origin fork did it: the barrier alone, and targets share
    /// their tiles for good (no discard, no stale-read rule, no remap rule). The
    /// counters still count what the rules would have found.
    Fork,
}

/// What the value of `VICTORY_ALIAS_TARGETS` asks for.
pub(crate) fn asked(value: Option<&str>) -> Mode {
    match value {
        Some("1") => Mode::Full,
        Some("2") => Mode::NoDiscard,
        Some("3") => Mode::Fork,
        _ => Mode::Off,
    }
}

/// `VICTORY_ALIAS_TARGETS=1`: render, depth and unordered-access textures that
/// stand on pool pages the title shows at more than one address are made on
/// those pages, sharing the card's memory as they share the console's. Unset or
/// `0`: off (the controller decides the default after measuring). `2` and `3`
/// are for finding out which rule matters ([`Mode`]).
pub(crate) fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| asked(std::env::var("VICTORY_ALIAS_TARGETS").ok().as_deref()))
}

/// Whether targets are made on physical pages at all.
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Whether a take-over is followed by a discard.
pub(crate) fn discards() -> bool {
    mode() == Mode::Full
}

/// Whether a target read after another wrote its pages, or remapped by the
/// title, is given memory of its own.
pub(crate) fn demotes() -> bool {
    matches!(mode(), Mode::Full | Mode::NoDiscard)
}

/// [`owner::prelude_discards`] if the mode discards.
pub(crate) fn prelude_discards(first: u32, written_by_prelude: bool) -> bool {
    discards() && owner::prelude_discards(first, written_by_prelude)
}

/// Why a target is not made on physical pages: the committed texture is made
/// instead. The first group says that the target is not a candidate, the second
/// that it was one and the host could not do it. Every refusal is counted by its
/// reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Reason {
    /// The target has no address.
    NoAddress,
    /// The target is smaller than a tile.
    TooSmall,
    /// The target has more than one sample.
    Multisampled,
    /// The target is not a two-dimensional texture.
    NotTexture2d,
    /// A depth texture shaders also write: its host copy has a colour twin, and
    /// the copies between the two do not follow aliasing barriers.
    DepthWithTwin,
    /// The host's resource heap tier is below 2.
    HeapTier,
    /// The host's tiled resources tier is below 2.
    TiledTier,
    /// The address is not on a tile.
    Misaligned,
    /// A page of the target is shown by no view of the title's pages.
    NotViewMemory,
    /// The pages belong to more than one section.
    SeveralSections,
    /// No page of the target is shown at another address too.
    NotAliased,
    /// A page of the target is shown in very many views: not a target's.
    TooManyViews,
    /// The section is over 2 GiB.
    SectionTooBig,
    /// The host reports no tiles for the reserved texture.
    NoTiles,
    /// The host texture has more than 32 tiles beyond the pages.
    TooManyOverflowTiles,
    /// A tiling puts tiles outside the texture.
    PlanOutOfRange,
    /// The tilings do not cover the texture's tiles exactly once.
    PlanMismatch,
    /// The host refused the reserved texture.
    ReservedFailed,
    /// The host refused a heap.
    HeapFailed,
    /// The host refused to map the tiles.
    MappingFailed,
}

impl Reason {
    /// Every reason, in the order of [`Reason::slot`].
    pub(crate) const ALL: [Reason; 20] = [
        Reason::NoAddress,
        Reason::TooSmall,
        Reason::Multisampled,
        Reason::NotTexture2d,
        Reason::DepthWithTwin,
        Reason::HeapTier,
        Reason::TiledTier,
        Reason::Misaligned,
        Reason::NotViewMemory,
        Reason::SeveralSections,
        Reason::NotAliased,
        Reason::TooManyViews,
        Reason::SectionTooBig,
        Reason::NoTiles,
        Reason::TooManyOverflowTiles,
        Reason::PlanOutOfRange,
        Reason::PlanMismatch,
        Reason::ReservedFailed,
        Reason::HeapFailed,
        Reason::MappingFailed,
    ];

    /// The place of the reason in [`Reason::ALL`] and in the counters.
    pub(crate) fn slot(self) -> usize {
        Self::ALL.iter().position(|reason| *reason == self).unwrap_or(0)
    }

    /// A short name for the log.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Reason::NoAddress => "no address",
            Reason::TooSmall => "under 64 KiB",
            Reason::Multisampled => "multisampled",
            Reason::NotTexture2d => "not a 2D texture",
            Reason::DepthWithTwin => "depth with a colour twin",
            Reason::HeapTier => "heap tier below 2",
            Reason::TiledTier => "tiled tier below 2",
            Reason::Misaligned => "address not on a page",
            Reason::NotViewMemory => "not view memory",
            Reason::SeveralSections => "pages of several sections",
            Reason::NotAliased => "no page shown twice",
            Reason::TooManyViews => "page in very many views",
            Reason::SectionTooBig => "section over 2 GiB",
            Reason::NoTiles => "no tiles",
            Reason::TooManyOverflowTiles => "over 32 extra tiles",
            Reason::PlanOutOfRange => "tiling out of range",
            Reason::PlanMismatch => "tiling does not cover",
            Reason::ReservedFailed => "reserved texture refused",
            Reason::HeapFailed => "heap refused",
            Reason::MappingFailed => "mapping refused",
        }
    }
}

/// What the layer knows of a target before it asks the host for anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shape {
    /// The title's address of the target, 0 when it has none.
    pub(crate) address: u64,
    /// The bytes of the target in the title's layout.
    pub(crate) bytes: u64,
    /// The samples per pixel.
    pub(crate) samples: u32,
    /// Whether the target is a two-dimensional texture.
    pub(crate) texture_2d: bool,
    /// A depth texture that shaders also write (it has a colour twin).
    pub(crate) depth_with_twin: bool,
}

/// What the host offers: the resource heap tier and the tiled resources tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tiers {
    pub(crate) heap: i32,
    pub(crate) tiled: i32,
}

/// The cheap part of the check: what the target and the host say, before any
/// page is looked up. Returns how many pages the target spans.
pub(crate) fn check_shape(shape: &Shape, tiers: Tiers) -> Result<u64, Reason> {
    if shape.address == 0 {
        return Err(Reason::NoAddress);
    }
    if shape.bytes < TILE_BYTES {
        return Err(Reason::TooSmall);
    }
    if shape.samples != 1 {
        return Err(Reason::Multisampled);
    }
    if !shape.texture_2d {
        return Err(Reason::NotTexture2d);
    }
    if shape.depth_with_twin {
        return Err(Reason::DepthWithTwin);
    }
    if tiers.heap < 2 {
        return Err(Reason::HeapTier);
    }
    if tiers.tiled < 2 {
        return Err(Reason::TiledTier);
    }
    if !shape.address.is_multiple_of(TILE_BYTES) {
        return Err(Reason::Misaligned);
    }
    if shape.bytes > MAX_SECTION_BYTES {
        return Err(Reason::SectionTooBig);
    }
    Ok(shape.bytes.div_ceil(TILE_BYTES))
}

/// What the title's views say of one page of the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageFact {
    /// The section of the page.
    pub(crate) section: usize,
    /// The page's number in the section.
    pub(crate) page: u32,
    /// At how many addresses the page is shown, this one included.
    pub(crate) shown: usize,
    /// The bytes of the section.
    pub(crate) section_bytes: u64,
}

/// A target that passed [`check_pages`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Eligible {
    /// The section all the pages are of.
    pub(crate) section: usize,
    /// The pages of the target in order: tile `i` of the host texture stands for
    /// `pages[i]`.
    pub(crate) pages: Vec<u32>,
}

/// The second part of the check: every page is shown by a view, all of one
/// section of at most 2 GiB, none shown in more than `many_views` views, and at
/// least one page is shown at another address too (a target nobody aliases gains
/// nothing from a reserved texture).
pub(crate) fn check_pages(facts: &[Option<PageFact>], many_views: usize) -> Result<Eligible, Reason> {
    let mut pages = Vec::with_capacity(facts.len());
    let mut section: Option<(usize, u64)> = None;
    let mut aliased = false;
    for fact in facts {
        let Some(fact) = fact else {
            return Err(Reason::NotViewMemory);
        };
        match section {
            None => section = Some((fact.section, fact.section_bytes)),
            Some((first, _)) if first != fact.section => return Err(Reason::SeveralSections),
            Some(_) => {}
        }
        if fact.shown > many_views {
            return Err(Reason::TooManyViews);
        }
        aliased |= fact.shown >= 2;
        pages.push(fact.page);
    }
    let (section, bytes) = section.ok_or(Reason::NotViewMemory)?;
    if !aliased {
        return Err(Reason::NotAliased);
    }
    if bytes > MAX_SECTION_BYTES {
        return Err(Reason::SectionTooBig);
    }
    Ok(Eligible { section, pages })
}

/// The third part: how many tiles the reserved texture has beyond the `pages`
/// the title shows for it, which have no page to stand on. At most
/// [`MAX_OVERFLOW_TILES`]; a texture with no tiles is refused.
pub(crate) fn check_overflow(total_tiles: u32, pages: usize) -> Result<u32, Reason> {
    if total_tiles == 0 {
        return Err(Reason::NoTiles);
    }
    let pages = u32::try_from(pages).unwrap_or(u32::MAX);
    let over = total_tiles.saturating_sub(pages);
    if over > MAX_OVERFLOW_TILES {
        return Err(Reason::TooManyOverflowTiles);
    }
    Ok(over)
}

/// What happens to targets, counted for the log.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Event {
    /// A use of a target on shared tiles was recorded.
    Use,
    /// A write took over pages another target used earlier in the same list.
    TakeOverNow,
    /// A list's first use of a target took over pages an earlier list left to
    /// another (found at submission).
    TakeOverLater,
    /// A target's first use (its tiles hold what their last owner left).
    FirstUse,
    /// An aliasing barrier was recorded.
    Barrier,
    /// A `DiscardResource` was recorded.
    Discard,
    /// A target was read after another wrote its pages (what the title expected
    /// there is gone).
    StaleSeen,
    /// A target was given memory of its own after such a read.
    StaleDemoted,
    /// A target was given memory of its own because the title remapped the pages
    /// it stands on.
    RemapDemoted,
    /// A demotion that could not be made (the target keeps sharing).
    DemotionFailed,
}

const EVENTS: usize = Event::DemotionFailed as usize + 1;

static EVENT_COUNTS: [AtomicU64; EVENTS] = [const { AtomicU64::new(0) }; EVENTS];

/// Counts `event` once.
pub(crate) fn note(event: Event) {
    EVENT_COUNTS[event as usize].fetch_add(1, Ordering::Relaxed);
}

/// The counts since the last call, and zero again.
fn take_events() -> [u64; EVENTS] {
    std::array::from_fn(|i| EVENT_COUNTS[i].swap(0, Ordering::Relaxed))
}

/// The line of the log, from the store's counters, the events of the last
/// `frames` frames and the events since the start.
pub(crate) fn line_text(mode: Mode, stats: &store::Stats, since: &[u64; EVENTS], frames: f64) -> String {
    let f = frames.max(1.0);
    let per = |e: Event| since[e as usize] as f64 / f;
    let mut fallbacks = String::new();
    for reason in Reason::ALL {
        let n = stats.fallbacks_for(reason);
        if n > 0 {
            if !fallbacks.is_empty() {
                fallbacks.push_str(", ");
            }
            fallbacks.push_str(&format!("{n} {}", reason.name()));
        }
    }
    if fallbacks.is_empty() {
        fallbacks.push_str("none");
    }
    format!(
        "targets on physical pages (VICTORY_ALIAS_TARGETS={}): {} alive on shared tiles ({} made since the start; {} given memory \
         of their own, {} MB, {} now); {} chunks of the title's pages held, {} MB ({} let go since the title freed their pages), \
         {} overflow tiles; {} MB held against {} MB that committed textures would hold: {} MB saved; per frame: {:.1} uses, \
         {:.2} take-overs in a list and {:.2} at submission, {:.2} first uses, {:.1} aliasing barriers, {:.1} discards, \
         {:.3} stale reads (a target read after another wrote its pages), {:.3} of them followed by memory of its own, {:.3} remapped by the title, {:.3} refused; \
         fell back to committed textures since the start: {} ({fallbacks})",
        match mode {
            Mode::Off => "0",
            Mode::Full => "1",
            Mode::NoDiscard => "2, no discard",
            Mode::Fork => "3, as the fork did it",
        },
        stats.shared(),
        stats.made,
        stats.demoted,
        stats.private_bytes >> 20,
        stats.private_heaps,
        stats.chunks,
        (stats.chunks * CHUNK_BYTES) >> 20,
        stats.chunks_released,
        stats.overflow_tiles,
        stats.physical_bytes() >> 20,
        stats.committed_bytes() >> 20,
        stats.saved_bytes() >> 20,
        per(Event::Use),
        per(Event::TakeOverNow),
        per(Event::TakeOverLater),
        per(Event::FirstUse),
        per(Event::Barrier),
        per(Event::Discard),
        per(Event::StaleSeen),
        per(Event::StaleDemoted),
        per(Event::RemapDemoted),
        per(Event::DemotionFailed),
        stats.fallbacks_total(),
    )
}

/// The frames' events for the log, taken (used by [`gpu::line`]).
pub(crate) fn take_line_events() -> [u64; EVENTS] {
    take_events()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIERS: Tiers = Tiers { heap: 2, tiled: 3 };

    fn shape() -> Shape {
        Shape { address: 0x2_0000_0000, bytes: 4 * TILE_BYTES, samples: 1, texture_2d: true, depth_with_twin: false }
    }

    fn fact(section: usize, page: u32, shown: usize) -> Option<PageFact> {
        Some(PageFact { section, page, shown, section_bytes: 512 << 20 })
    }

    #[test]
    fn a_one_turns_the_switch_on_and_two_and_three_are_for_finding_out_what_matters() {
        assert_eq!(asked(Some("1")), Mode::Full);
        assert_eq!(asked(Some("2")), Mode::NoDiscard);
        assert_eq!(asked(Some("3")), Mode::Fork);
        for off in [None, Some("0"), Some(""), Some("true"), Some("4"), Some(" 1")] {
            assert_eq!(asked(off), Mode::Off, "{off:?}");
        }
    }

    #[test]
    fn the_sizes_are_the_ones_the_design_names() {
        assert_eq!(TILE_BYTES, 64 * 1024);
        assert_eq!(CHUNK_BYTES, 16 * 1024 * 1024);
        assert_eq!(OVERFLOW_CHUNK_BYTES, 4 * 1024 * 1024);
        assert_eq!(MAX_SECTION_BYTES, 2 * 1024 * 1024 * 1024);
        assert_eq!(MAX_OVERFLOW_TILES, 32);
    }

    #[test]
    fn a_target_the_design_takes_passes_the_shape_check_and_says_how_many_pages() {
        assert_eq!(check_shape(&shape(), TIERS), Ok(4));
        let mut odd = shape();
        odd.bytes = 3 * TILE_BYTES + 1;
        assert_eq!(check_shape(&odd, TIERS), Ok(4), "a part of a page is a page");
        odd.bytes = TILE_BYTES;
        assert_eq!(check_shape(&odd, TIERS), Ok(1), "64 KiB is the least");
    }

    #[test]
    fn each_thing_that_rules_a_target_out_is_named() {
        let refused = |change: &dyn Fn(&mut Shape), tiers: Tiers| {
            let mut shape = shape();
            change(&mut shape);
            check_shape(&shape, tiers)
        };
        assert_eq!(refused(&|s| s.address = 0, TIERS), Err(Reason::NoAddress));
        assert_eq!(refused(&|s| s.bytes = TILE_BYTES - 1, TIERS), Err(Reason::TooSmall));
        assert_eq!(refused(&|s| s.samples = 4, TIERS), Err(Reason::Multisampled));
        assert_eq!(refused(&|s| s.samples = 0, TIERS), Err(Reason::Multisampled));
        assert_eq!(refused(&|s| s.texture_2d = false, TIERS), Err(Reason::NotTexture2d));
        assert_eq!(refused(&|s| s.depth_with_twin = true, TIERS), Err(Reason::DepthWithTwin));
        assert_eq!(refused(&|_| {}, Tiers { heap: 1, tiled: 3 }), Err(Reason::HeapTier));
        assert_eq!(refused(&|_| {}, Tiers { heap: 0, tiled: 0 }), Err(Reason::HeapTier));
        assert_eq!(refused(&|_| {}, Tiers { heap: 2, tiled: 1 }), Err(Reason::TiledTier));
        assert_eq!(refused(&|s| s.address += 4096, TIERS), Err(Reason::Misaligned));
        assert_eq!(refused(&|s| s.bytes = MAX_SECTION_BYTES + 1, TIERS), Err(Reason::SectionTooBig));
        // The least tiers are heap tier 2 and tiled tier 2.
        assert_eq!(check_shape(&shape(), Tiers { heap: 2, tiled: 2 }), Ok(4));
        assert_eq!(check_shape(&shape(), Tiers { heap: 1, tiled: 2 }), Err(Reason::HeapTier));
    }

    #[test]
    fn pages_of_one_section_with_one_shown_twice_are_taken() {
        let facts = [fact(7, 3, 1), fact(7, 4, 2), fact(7, 5, 1)];
        let eligible = check_pages(&facts, 64).unwrap();
        assert_eq!(eligible, Eligible { section: 7, pages: vec![3, 4, 5] });
        // The pages need not follow each other.
        let facts = [fact(7, 9, 2), fact(7, 2, 2)];
        assert_eq!(check_pages(&facts, 64).unwrap().pages, vec![9, 2]);
    }

    #[test]
    fn a_page_no_view_shows_rules_the_target_out() {
        assert_eq!(check_pages(&[], 64), Err(Reason::NotViewMemory));
        assert_eq!(check_pages(&[fact(1, 0, 2), None], 64), Err(Reason::NotViewMemory));
    }

    #[test]
    fn pages_of_two_sections_are_refused_even_when_their_numbers_touch() {
        assert_eq!(check_pages(&[fact(1, 4, 2), fact(2, 5, 2)], 64), Err(Reason::SeveralSections));
    }

    #[test]
    fn a_target_whose_pages_are_shown_once_each_is_not_aliased() {
        assert_eq!(check_pages(&[fact(1, 0, 1), fact(1, 1, 1)], 64), Err(Reason::NotAliased));
        assert_eq!(check_pages(&[fact(1, 0, 0)], 64), Err(Reason::NotAliased));
    }

    #[test]
    fn a_page_in_very_many_views_is_a_filler_not_a_target() {
        assert_eq!(check_pages(&[fact(1, 0, 2), fact(1, 1, 65)], 64), Err(Reason::TooManyViews));
        assert!(check_pages(&[fact(1, 0, 2), fact(1, 1, 64)], 64).is_ok());
    }

    #[test]
    fn a_section_over_two_gib_is_a_streaming_pool_and_is_left_alone() {
        let big = |bytes| Some(PageFact { section: 1, page: 0, shown: 2, section_bytes: bytes });
        assert_eq!(check_pages(&[big(MAX_SECTION_BYTES + 1)], 64), Err(Reason::SectionTooBig));
        assert!(check_pages(&[big(MAX_SECTION_BYTES)], 64).is_ok());
    }

    #[test]
    fn the_tiles_a_texture_has_beyond_its_pages_are_overflow_up_to_32() {
        assert_eq!(check_overflow(4, 4), Ok(0));
        assert_eq!(check_overflow(5, 4), Ok(1));
        assert_eq!(check_overflow(36, 4), Ok(32));
        assert_eq!(check_overflow(37, 4), Err(Reason::TooManyOverflowTiles));
        assert_eq!(check_overflow(3, 4), Ok(0), "fewer tiles than pages leaves pages unused, nothing over");
        assert_eq!(check_overflow(0, 4), Err(Reason::NoTiles));
        assert_eq!(check_overflow(u32::MAX, 0), Err(Reason::TooManyOverflowTiles));
    }

    #[test]
    fn every_reason_has_its_own_slot_and_name() {
        let slots: Vec<usize> = Reason::ALL.iter().map(|r| r.slot()).collect();
        assert_eq!(slots, (0..Reason::ALL.len()).collect::<Vec<_>>());
        let mut names: Vec<&str> = Reason::ALL.iter().map(|r| r.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Reason::ALL.len());
    }

    #[test]
    fn the_line_names_what_is_alive_what_is_saved_and_why_targets_fell_back() {
        let stats = store::Stats {
            chunks: 40,
            chunks_made: 52,
            chunks_released: 12,
            overflow_tiles: 3,
            overflow_heaps: 1,
            private_heaps: 2,
            private_bytes: 8 << 20,
            alive: 100,
            made: 130,
            alive_bytes: 1000 << 20,
            demoted: 5,
            ..Default::default()
        };
        let mut stats = stats;
        stats.fallbacks[Reason::NotAliased.slot()] = 700;
        stats.fallbacks[Reason::SectionTooBig.slot()] = 20;
        let mut since = [0u64; EVENTS];
        since[Event::Barrier as usize] = 200;
        since[Event::Discard as usize] = 150;
        since[Event::TakeOverNow as usize] = 50;
        since[Event::StaleSeen as usize] = 1;
        let line = line_text(Mode::Full, &stats, &since, 100.0);
        assert!(line.contains("98 alive on shared tiles (130 made since the start; 5 given memory of their own, 8 MB, 2 now)"), "{line}");
        assert!(line.contains("40 chunks of the title's pages held, 640 MB (12 let go"), "{line}");
        assert!(line.contains("3 overflow tiles"), "{line}");
        assert!(line.contains("MB saved"), "{line}");
        assert!(line.contains("2.0 aliasing barriers, 1.5 discards"), "{line}");
        assert!(line.contains("0.010 stale reads"), "{line}");
        assert!(line.contains("fell back to committed textures since the start: 720 (700 no page shown twice, 20 section over 2 GiB)"), "{line}");
        // Nothing fell back.
        let line = line_text(Mode::Fork, &store::Stats::default(), &since, 0.0);
        assert!(line.contains("since the start: 0 (none)"), "{line}");
    }
}
