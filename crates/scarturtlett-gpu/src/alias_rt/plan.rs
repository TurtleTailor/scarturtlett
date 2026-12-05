//! The mapping plan: from the tiling of a reserved texture to the calls that map
//! its tiles.
//!
//! A reserved texture has `total_tiles` tiles, numbered in the order of its
//! subresources (all the mips of slice 0, then slice 1, ...). The host says
//! where each standard mip starts and how many tiles the packed tail takes
//! ([`TileLayout`]); [`build_plan`] turns that into [`PlanEntry`]s, and checks
//! that together they cover every tile once, so that no tile of the texture is
//! left without memory. [`split_calls`] then cuts the entries into calls of the
//! shape `UpdateTileMappings` takes: a run of tiles of one subresource, from a
//! coordinate, into one heap, as ranges of heap tiles.
//!
//! Nothing here touches a device. The plan is built before any chunk or overflow
//! tile is taken, so a texture the host describes wrongly costs nothing.
//!
//! Restated from the clean-room foundation of this repository
//! (`crates/st-gpu/src/d3d12/alias/plan.rs`), which itself restates the shape of
//! the mapping calls of the origin fork's `alias_rt.rs` (see `PORTS.md`). The
//! difference from the fork is the check: the fork guessed where the packed tail
//! of a later array slice lies and mapped what it found; here the entries must
//! tile `0..total_tiles` exactly once or the layout is refused, so no tile of a
//! reserved texture is ever left unmapped (a write to an unmapped tile is lost
//! and a read of it gives zeros: blocks of a target that never show what was
//! drawn).

use super::Reason;

/// The start the host reports for a subresource that is part of the packed tail.
pub const PACKED_TILE: u32 = u32::MAX;

/// What the host says of the tiles of one standard subresource (an entry of
/// `GetResourceTiling`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubTiling {
    /// Tiles across.
    pub width: u32,
    /// Tiles down.
    pub height: u32,
    /// Tiles deep.
    pub depth: u32,
    /// The first tile of the subresource in the whole texture, [`PACKED_TILE`]
    /// for a subresource of the packed tail.
    pub start: u32,
}

/// What the host says of the packed tail (`D3D12_PACKED_MIP_INFO`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PackedInfo {
    /// The mips of each slice that have tiles of their own.
    pub standard_mips: u32,
    /// The tiles of the packed tail of one slice; 0 when no mip is packed.
    pub tail_tiles: u32,
    /// The first tile of the tail of the first slice.
    pub tail_start: u32,
}

/// All the host says of the tiling of a reserved texture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileLayout {
    /// The tiles of the whole texture.
    pub total_tiles: u32,
    /// The mips of each slice.
    pub mips: u32,
    /// The array slices.
    pub slices: u32,
    /// The packed tail.
    pub packed: PackedInfo,
    /// The tiling of each subresource, slice by slice: subresource
    /// `slice * mips + mip` is `tilings[slice * mips + mip]`.
    pub tilings: Vec<SubTiling>,
}

/// How an entry's tiles are laid out for a coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// A standard mip, `width` by `height` tiles, rows first.
    Standard {
        /// Tiles across.
        width: u32,
        /// Tiles down.
        height: u32,
    },
    /// The packed tail: counted along x from the first packed subresource.
    Packed,
}

/// A run of consecutive tiles of the texture that belong to one subresource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanEntry {
    /// The subresource the coordinates name (for a tail, its first packed mip).
    pub subresource: u32,
    /// How coordinates are counted.
    pub shape: Shape,
    /// The first tile in the whole texture.
    pub start: u32,
    /// How many tiles.
    pub count: u32,
}

/// The entries that map every tile of a texture exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// In subresource order.
    pub entries: Vec<PlanEntry>,
    /// The tiles of the texture.
    pub total_tiles: u32,
}

/// Why a layout cannot be planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
    /// The layout has no tiling for a standard subresource it names.
    MissingTiling {
        /// The subresource.
        subresource: u32,
    },
    /// An entry reaches past the last tile.
    OutOfRange {
        /// The subresource.
        subresource: u32,
        /// Its first tile.
        start: u32,
        /// Its tiles.
        count: u32,
        /// The tiles of the texture.
        total: u32,
    },
    /// The entries leave tile `tile` unmapped, with entries after it.
    Gap {
        /// The first tile nothing maps.
        tile: u32,
    },
    /// Two entries map tile `tile`.
    Overlap {
        /// The first tile mapped twice.
        tile: u32,
    },
    /// The entries stop after `covered` tiles of `total`.
    Short {
        /// The tiles mapped.
        covered: u32,
        /// The tiles of the texture.
        total: u32,
    },
}

impl PlanError {
    /// The reason a refusal for this error is counted under.
    pub fn reason(&self) -> Reason {
        match self {
            PlanError::MissingTiling { .. } | PlanError::OutOfRange { .. } => {
                Reason::PlanOutOfRange
            }
            PlanError::Gap { .. } | PlanError::Overlap { .. } | PlanError::Short { .. } => {
                Reason::PlanMismatch
            }
        }
    }
}

/// Plans the mapping of a texture of `layout`.
///
/// Every standard mip of every slice is an entry at the start the host gives it.
/// The packed tail of slice 0 is at `tail_start`; the tail of a later slice
/// follows the last standard mip of its own slice, or, when it has none, what the
/// slices before it took. The host does not say where the tails of later slices
/// are, so the result is checked: the entries must tile `0..total_tiles` with no
/// hole and no overlap, or the layout is refused.
pub fn build_plan(layout: &TileLayout) -> Result<Plan, PlanError> {
    let total = layout.total_tiles;
    let mips = layout.mips.max(1);
    let slices = layout.slices.max(1);
    let standard_mips = layout.packed.standard_mips.min(mips);
    let mut entries = Vec::new();
    let mut cursor = 0u64;
    let check = |subresource: u32, start: u64, count: u64| -> Result<(u32, u32), PlanError> {
        match (u32::try_from(start), u32::try_from(count)) {
            (Ok(first), Ok(tiles)) if start + count <= u64::from(total) => Ok((first, tiles)),
            _ => Err(PlanError::OutOfRange {
                subresource,
                start: u32::try_from(start).unwrap_or(u32::MAX),
                count: u32::try_from(count).unwrap_or(u32::MAX),
                total,
            }),
        }
    };
    for slice in 0..slices {
        let mut slice_end: Option<u64> = None;
        for mip in 0..standard_mips {
            let subresource = slice * mips + mip;
            let tiling = layout
                .tilings
                .get(subresource as usize)
                .ok_or(PlanError::MissingTiling { subresource })?;
            let count =
                u64::from(tiling.width) * u64::from(tiling.height) * u64::from(tiling.depth);
            if count == 0 || tiling.start == PACKED_TILE {
                continue;
            }
            let start = u64::from(tiling.start);
            let (first, tiles) = check(subresource, start, count)?;
            entries.push(PlanEntry {
                subresource,
                shape: Shape::Standard {
                    width: tiling.width.max(1),
                    height: tiling.height.max(1),
                },
                start: first,
                count: tiles,
            });
            slice_end = Some(slice_end.map_or(start + count, |end| end.max(start + count)));
        }
        if layout.packed.tail_tiles > 0 && standard_mips < mips {
            let subresource = slice * mips + standard_mips;
            let count = u64::from(layout.packed.tail_tiles);
            let start = if slice == 0 {
                u64::from(layout.packed.tail_start)
            } else {
                slice_end.unwrap_or(cursor)
            };
            let (first, tiles) = check(subresource, start, count)?;
            entries.push(PlanEntry {
                subresource,
                shape: Shape::Packed,
                start: first,
                count: tiles,
            });
            slice_end = Some(slice_end.map_or(start + count, |end| end.max(start + count)));
        }
        cursor = cursor.max(slice_end.unwrap_or(cursor));
    }
    // Every tile exactly once.
    let mut order: Vec<&PlanEntry> = entries.iter().collect();
    order.sort_by_key(|entry| entry.start);
    let mut next = 0u32;
    for entry in order {
        if entry.start < next {
            return Err(PlanError::Overlap { tile: entry.start });
        }
        if entry.start > next {
            return Err(PlanError::Gap { tile: next });
        }
        next = entry.start + entry.count;
    }
    if next < total {
        return Err(PlanError::Short {
            covered: next,
            total,
        });
    }
    Ok(Plan {
        entries,
        total_tiles: total,
    })
}

/// Which host heap a tile is in. Two tiles are in one heap when their keys are
/// equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeapKey {
    /// A chunk of the store, by its number.
    Chunk(u32),
    /// A heap of overflow tiles, by its place in the pool.
    Overflow(usize),
}

/// Where one tile of the texture is to be mapped: tile `tile` of the heap `heap`.
#[derive(Debug, Clone)]
pub struct Target<H> {
    /// Which heap, for the comparison of neighbours.
    pub key: HeapKey,
    /// The tile in the heap.
    pub tile: u32,
    /// The heap itself.
    pub heap: H,
}

/// One call of `UpdateTileMappings`: `tiles` tiles of `subresource` from the
/// coordinate `(x, y, z)`, in the order the texture numbers them, to the ranges
/// `runs` of `heap` (`(first tile, count)` each, in order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapCall<H> {
    /// The subresource of the coordinate.
    pub subresource: u32,
    /// Tile column.
    pub x: u32,
    /// Tile row.
    pub y: u32,
    /// Tile layer.
    pub z: u32,
    /// The tiles mapped.
    pub tiles: u32,
    /// The heap every range is in.
    pub heap: H,
    /// The ranges, which add up to `tiles`.
    pub runs: Vec<(u32, u32)>,
}

/// Cuts consecutive tile numbers of one heap into `(first, count)` runs, in the
/// order given: a number that does not follow the one before it starts a run.
pub fn coalesce_runs(tiles: &[u32]) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &tile in tiles {
        match runs.last_mut() {
            Some(last) if last.0.checked_add(last.1) == Some(tile) => last.1 += 1,
            _ => runs.push((tile, 1)),
        }
    }
    runs
}

/// Cuts `plan` into calls. `targets[i]` is where tile `i` of the texture goes:
/// the tiles of one entry that go to the same heap are one call, whose ranges are
/// the runs of their tiles in that heap.
pub fn split_calls<H: Clone>(
    plan: &Plan,
    targets: &[Target<H>],
) -> Result<Vec<MapCall<H>>, PlanError> {
    if (targets.len() as u64) < u64::from(plan.total_tiles) {
        return Err(PlanError::Short {
            covered: u32::try_from(targets.len()).unwrap_or(u32::MAX),
            total: plan.total_tiles,
        });
    }
    let mut calls = Vec::new();
    for entry in &plan.entries {
        let tiles = &targets[entry.start as usize..(entry.start + entry.count) as usize];
        let mut offset = 0usize;
        while offset < tiles.len() {
            let key = tiles[offset].key;
            let span = tiles[offset..]
                .iter()
                .take_while(|target| target.key == key)
                .count();
            let numbers: Vec<u32> = tiles[offset..offset + span]
                .iter()
                .map(|target| target.tile)
                .collect();
            let at = offset as u32;
            let (x, y, z) = match entry.shape {
                Shape::Packed => (at, 0, 0),
                Shape::Standard { width, height } => {
                    (at % width, (at / width) % height, at / (width * height))
                }
            };
            calls.push(MapCall {
                subresource: entry.subresource,
                x,
                y,
                z,
                tiles: span as u32,
                heap: tiles[offset].heap.clone(),
                runs: coalesce_runs(&numbers),
            });
            offset += span;
        }
    }
    Ok(calls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alias_rt::Reason;

    fn std_tiling(width: u32, height: u32, start: u32) -> SubTiling {
        SubTiling {
            width,
            height,
            depth: 1,
            start,
        }
    }

    fn packed_tiling() -> SubTiling {
        SubTiling {
            width: 0,
            height: 0,
            depth: 0,
            start: PACKED_TILE,
        }
    }

    fn standard(sub: u32, width: u32, height: u32, start: u32, count: u32) -> PlanEntry {
        PlanEntry {
            subresource: sub,
            shape: Shape::Standard { width, height },
            start,
            count,
        }
    }

    fn tail(sub: u32, start: u32, count: u32) -> PlanEntry {
        PlanEntry {
            subresource: sub,
            shape: Shape::Packed,
            start,
            count,
        }
    }

    fn layout(
        total_tiles: u32,
        mips: u32,
        slices: u32,
        packed: PackedInfo,
        tilings: Vec<SubTiling>,
    ) -> TileLayout {
        TileLayout {
            total_tiles,
            mips,
            slices,
            packed,
            tilings,
        }
    }

    const NO_TAIL: PackedInfo = PackedInfo {
        standard_mips: 1,
        tail_tiles: 0,
        tail_start: 0,
    };

    #[test]
    fn consecutive_tiles_make_one_run() {
        assert_eq!(coalesce_runs(&[]), vec![]);
        assert_eq!(coalesce_runs(&[5]), vec![(5, 1)]);
        assert_eq!(
            coalesce_runs(&[0, 1, 2, 10, 11, 3, 4]),
            vec![(0, 3), (10, 2), (3, 2)]
        );
        assert_eq!(coalesce_runs(&[7, 7, 8]), vec![(7, 1), (7, 2)]);
        assert_eq!(coalesce_runs(&[4, 3, 2]), vec![(4, 1), (3, 1), (2, 1)]);
        assert_eq!(
            coalesce_runs(&[u32::MAX - 1, u32::MAX]),
            vec![(u32::MAX - 1, 2)]
        );
    }

    #[test]
    fn a_texture_of_one_standard_mip_is_one_entry() {
        let plan = build_plan(&layout(4, 1, 1, NO_TAIL, vec![std_tiling(2, 2, 0)])).unwrap();
        assert_eq!(plan.entries, vec![standard(0, 2, 2, 0, 4)]);
        assert_eq!(plan.total_tiles, 4);
    }

    #[test]
    fn a_mip_chain_ends_in_the_packed_tail() {
        // Four mips, the first two standard; the other two share one tail tile.
        let packed = PackedInfo {
            standard_mips: 2,
            tail_tiles: 1,
            tail_start: 20,
        };
        let tilings = vec![
            std_tiling(4, 4, 0),
            std_tiling(2, 2, 16),
            packed_tiling(),
            packed_tiling(),
        ];
        let plan = build_plan(&layout(21, 4, 1, packed, tilings)).unwrap();
        assert_eq!(
            plan.entries,
            vec![
                standard(0, 4, 4, 0, 16),
                standard(1, 2, 2, 16, 4),
                tail(2, 20, 1)
            ]
        );
    }

    #[test]
    fn every_slice_of_an_array_has_its_own_standard_mips_and_its_own_tail() {
        // Two slices of two mips: the first mip standard, the second packed.
        let packed = PackedInfo {
            standard_mips: 1,
            tail_tiles: 1,
            tail_start: 4,
        };
        let tilings = vec![
            std_tiling(2, 2, 0),
            packed_tiling(),
            std_tiling(2, 2, 5),
            packed_tiling(),
        ];
        let plan = build_plan(&layout(10, 2, 2, packed, tilings)).unwrap();
        assert_eq!(
            plan.entries,
            vec![
                standard(0, 2, 2, 0, 4),
                tail(1, 4, 1),
                standard(2, 2, 2, 5, 4),
                tail(3, 9, 1)
            ],
            "the tail of the second slice follows its standard mips"
        );
    }

    #[test]
    fn a_texture_that_is_all_tail_has_one_tail_per_slice_one_after_the_other() {
        let packed = PackedInfo {
            standard_mips: 0,
            tail_tiles: 1,
            tail_start: 0,
        };
        let tilings = vec![packed_tiling(); 6];
        let plan = build_plan(&layout(1, 3, 1, packed, tilings.clone())).unwrap();
        assert_eq!(plan.entries, vec![tail(0, 0, 1)]);
        let plan = build_plan(&layout(2, 3, 2, packed, tilings)).unwrap();
        assert_eq!(plan.entries, vec![tail(0, 0, 1), tail(3, 1, 1)]);
    }

    #[test]
    fn a_standard_mip_with_no_tiles_or_the_packed_marker_is_not_planned() {
        let packed = PackedInfo {
            standard_mips: 3,
            tail_tiles: 0,
            tail_start: 0,
        };
        let tilings = vec![std_tiling(1, 1, 0), std_tiling(0, 0, 1), packed_tiling()];
        let plan = build_plan(&layout(1, 3, 1, packed, tilings)).unwrap();
        assert_eq!(plan.entries, vec![standard(0, 1, 1, 0, 1)]);
    }

    #[test]
    fn a_tiling_past_the_end_is_an_error_and_says_where() {
        let err = build_plan(&layout(3, 1, 1, NO_TAIL, vec![std_tiling(2, 2, 0)])).unwrap_err();
        assert_eq!(
            err,
            PlanError::OutOfRange {
                subresource: 0,
                start: 0,
                count: 4,
                total: 3
            }
        );
        assert_eq!(err.reason(), Reason::PlanOutOfRange);
        // A start near the top of the range must not wrap.
        let err = build_plan(&layout(
            8,
            1,
            1,
            NO_TAIL,
            vec![std_tiling(2, 2, u32::MAX - 1)],
        ))
        .unwrap_err();
        assert_eq!(err.reason(), Reason::PlanOutOfRange);
    }

    #[test]
    fn a_tail_past_the_end_is_an_error_too() {
        let packed = PackedInfo {
            standard_mips: 1,
            tail_tiles: 2,
            tail_start: 4,
        };
        let tilings = vec![std_tiling(2, 2, 0), packed_tiling()];
        let err = build_plan(&layout(5, 2, 1, packed, tilings)).unwrap_err();
        assert_eq!(
            err,
            PlanError::OutOfRange {
                subresource: 1,
                start: 4,
                count: 2,
                total: 5
            }
        );
    }

    #[test]
    fn a_missing_tiling_is_an_error() {
        let err = build_plan(&layout(
            8,
            2,
            1,
            PackedInfo {
                standard_mips: 2,
                ..NO_TAIL
            },
            vec![std_tiling(2, 2, 0)],
        ))
        .unwrap_err();
        assert_eq!(err, PlanError::MissingTiling { subresource: 1 });
        assert_eq!(err.reason(), Reason::PlanOutOfRange);
    }

    #[test]
    fn tiles_no_entry_covers_are_a_mismatch() {
        // Eight tiles, the plan reaches six.
        let err = build_plan(&layout(8, 1, 1, NO_TAIL, vec![std_tiling(3, 2, 0)])).unwrap_err();
        assert_eq!(
            err,
            PlanError::Short {
                covered: 6,
                total: 8
            }
        );
        assert_eq!(err.reason(), Reason::PlanMismatch);
        // Two mips that follow each other cover eight tiles exactly.
        let packed = PackedInfo {
            standard_mips: 2,
            ..NO_TAIL
        };
        let tilings = vec![std_tiling(2, 2, 0), std_tiling(2, 2, 4)];
        assert!(build_plan(&layout(8, 2, 1, packed, tilings)).is_ok());
    }

    #[test]
    fn a_hole_and_an_overlap_are_told_apart() {
        let two = PackedInfo {
            standard_mips: 2,
            ..NO_TAIL
        };
        let hole = build_plan(&layout(
            9,
            2,
            1,
            two,
            vec![std_tiling(2, 2, 0), std_tiling(2, 2, 5)],
        ))
        .unwrap_err();
        assert_eq!(hole, PlanError::Gap { tile: 4 });
        assert_eq!(hole.reason(), Reason::PlanMismatch);
        let overlap = build_plan(&layout(
            7,
            2,
            1,
            two,
            vec![std_tiling(2, 2, 0), std_tiling(2, 2, 3)],
        ))
        .unwrap_err();
        assert_eq!(overlap, PlanError::Overlap { tile: 3 });
        assert_eq!(overlap.reason(), Reason::PlanMismatch);
    }

    fn target(chunk: u32, tile: u32) -> Target<u32> {
        Target {
            key: HeapKey::Chunk(chunk),
            tile,
            heap: 100 + chunk,
        }
    }

    fn call(
        sub: u32,
        at: (u32, u32, u32),
        tiles: u32,
        heap: u32,
        runs: &[(u32, u32)],
    ) -> MapCall<u32> {
        MapCall {
            subresource: sub,
            x: at.0,
            y: at.1,
            z: at.2,
            tiles,
            heap,
            runs: runs.to_vec(),
        }
    }

    fn plan_of(total: u32, entries: Vec<PlanEntry>) -> Plan {
        Plan {
            entries,
            total_tiles: total,
        }
    }

    #[test]
    fn tiles_of_one_heap_in_a_row_are_one_call() {
        let plan = plan_of(4, vec![standard(0, 2, 2, 0, 4)]);
        let targets: Vec<_> = (10..14).map(|tile| target(3, tile)).collect();
        assert_eq!(
            split_calls(&plan, &targets).unwrap(),
            vec![call(0, (0, 0, 0), 4, 103, &[(10, 4)])]
        );
    }

    #[test]
    fn a_change_of_heap_starts_a_new_call_at_the_right_coordinate() {
        // A 4 by 2 mip: three tiles in chunk 1, five in chunk 2.
        let plan = plan_of(8, vec![standard(0, 4, 2, 0, 8)]);
        let mut targets: Vec<_> = (0..3).map(|tile| target(1, tile)).collect();
        targets.extend((7..12).map(|tile| target(2, tile)));
        assert_eq!(
            split_calls(&plan, &targets).unwrap(),
            vec![
                call(0, (0, 0, 0), 3, 101, &[(0, 3)]),
                call(0, (3, 0, 0), 5, 102, &[(7, 5)]),
            ]
        );
        // The split falls in the second row of the mip.
        let mut targets: Vec<_> = (0..5).map(|tile| target(1, tile)).collect();
        targets.extend((0..3).map(|tile| target(2, tile)));
        let calls = split_calls(&plan, &targets).unwrap();
        assert_eq!(calls[1], call(0, (1, 1, 0), 3, 102, &[(0, 3)]));
    }

    #[test]
    fn tiles_that_are_not_next_to_each_other_in_the_heap_are_several_runs_of_one_call() {
        let plan = plan_of(5, vec![standard(0, 5, 1, 0, 5)]);
        let targets = vec![
            target(1, 5),
            target(1, 6),
            target(1, 0),
            target(1, 40),
            target(1, 41),
        ];
        assert_eq!(
            split_calls(&plan, &targets).unwrap(),
            vec![call(0, (0, 0, 0), 5, 101, &[(5, 2), (0, 1), (40, 2)])]
        );
    }

    #[test]
    fn each_entry_has_its_own_calls_and_a_tail_counts_along_x() {
        let plan = plan_of(
            7,
            vec![
                standard(0, 2, 2, 0, 4),
                standard(1, 1, 1, 4, 1),
                tail(2, 5, 2),
            ],
        );
        let targets: Vec<_> = (0..7).map(|tile| target(0, tile + 100)).collect();
        let calls = split_calls(&plan, &targets).unwrap();
        assert_eq!(
            calls,
            vec![
                call(0, (0, 0, 0), 4, 100, &[(100, 4)]),
                call(1, (0, 0, 0), 1, 100, &[(104, 1)]),
                call(2, (0, 0, 0), 2, 100, &[(105, 2)]),
            ]
        );
        // A tail that changes heap carries on from its tile offset.
        let mut targets: Vec<_> = (0..6).map(|tile| target(0, tile)).collect();
        targets.push(target(9, 0));
        let calls = split_calls(&plan, &targets).unwrap();
        assert_eq!(calls[2], call(2, (0, 0, 0), 1, 100, &[(5, 1)]));
        assert_eq!(calls[3], call(2, (1, 0, 0), 1, 109, &[(0, 1)]));
    }

    #[test]
    fn overflow_heaps_and_chunks_are_different_heaps_even_with_the_same_number() {
        let plan = plan_of(2, vec![standard(0, 2, 1, 0, 2)]);
        let targets = vec![
            target(0, 3),
            Target {
                key: HeapKey::Overflow(0),
                tile: 4,
                heap: 7,
            },
        ];
        let calls = split_calls(&plan, &targets).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[0].heap, calls[1].heap), (100, 7));
    }

    #[test]
    fn too_few_targets_are_an_error_not_a_panic() {
        let plan = plan_of(4, vec![standard(0, 2, 2, 0, 4)]);
        let targets: Vec<_> = (0..3).map(|tile| target(0, tile)).collect();
        assert!(split_calls(&plan, &targets).is_err());
    }
}
