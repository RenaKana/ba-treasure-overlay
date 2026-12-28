use crate::{
    grid::{Coord, Map2d},
    problem::{GameState, Item},
    snapshot::{GridPlacement, PlacementConstraint},
};
use anyhow::{anyhow, ensure, Result};
use rand::prelude::*;
use rand_pcg::Pcg64Mcg;
use std::{collections::BTreeMap, num::NonZeroUsize};

// One 4-bit countdown per row holds every legal outstanding width (0..8).
// The map below only allocates reachable frontiers, even for 9-wide items.
type WBits = u32;
const BITS_PER_ROW: usize = 4;

fn get_w<const BITS: usize>(w_bits: WBits, row: usize) -> usize {
    ((w_bits >> (row * BITS)) & ((1 << BITS) - 1)) as usize
}
fn set_w<const BITS: usize>(w_bits: WBits, row: usize, value: usize) -> WBits {
    let mask = (1 << BITS) - 1;
    debug_assert!(value <= mask as usize);
    let shift = row * BITS;
    (w_bits & !(mask << shift)) | ((value as WBits) << shift)
}
fn dec_w<const BITS: usize>(w_bits: WBits, row: usize) -> WBits {
    set_w::<BITS>(w_bits, row, get_w::<BITS>(w_bits, row).saturating_sub(1))
}
fn fill_w_if_placeable<const BITS: usize>(w_bits: WBits, row: usize, item: Item) -> Option<WBits> {
    let mut next = w_bits;
    for r in row..row + item.height() {
        if get_w::<BITS>(next, r) != 0 {
            return None;
        }
        next = set_w::<BITS>(next, r, item.width() - 1);
    }
    Some(next)
}

// A state's paths are a disjoint union of weighted predecessor branches.
// Store only choices and placements. A forced empty step can just share its
// predecessor's list. None is the start (one empty prefix), not a placement.
type Link = Option<NonZeroUsize>;

#[derive(Clone, Copy, Default)]
struct Paths {
    ways: u64,
    head: Link,
}

struct Branch {
    prefix: Paths,
    alternative: Link,
    placement: Option<(u8, u8, u8, bool)>, // row, col, group, rotated
}

impl Paths {
    fn extend(
        &mut self,
        prefix: Paths,
        placement: Option<(u8, u8, u8, bool)>,
        history: &mut Vec<Branch>,
    ) -> Result<()> {
        if self.ways == 0 && placement.is_none() {
            *self = prefix;
            return Ok(());
        }
        add_count(&mut self.ways, prefix.ways)?;
        history.push(Branch {
            prefix,
            alternative: self.head,
            placement,
        });
        self.head = NonZeroUsize::new(history.len());
        Ok(())
    }

    // Ranks [0, ways) correspond one-to-one to complete legal layouts. A
    // branch owns exactly as many consecutive ranks as paths into its prefix.
    // After subtracting earlier branches the residual rank is already uniform
    // within that prefix: no new RNG call or DP lookup is needed per cell.
    fn record(self, mut rank: u64, history: &[Branch], counts: &mut TopLeftCounts) {
        debug_assert!(rank < self.ways);
        let mut current = self.head;
        while let Some(link) = current {
            let branch = &history[link.get() - 1];
            if rank >= branch.prefix.ways {
                rank -= branch.prefix.ways;
                current = branch.alternative;
            } else {
                if let Some((row, col, item, rotated)) = branch.placement {
                    let coord = Coord::new(row as usize, col as usize);
                    counts.add(&Placement::new(coord, item as usize, rotated), 1);
                }
                current = branch.prefix.head;
            }
        }
        debug_assert_eq!(rank, 0);
    }
}

/// 3アイテムについて、各マスにアイテムが置かれる確率を計算する。
pub fn calc_probabilities_all(state: &GameState, sample_count: u64) -> Result<Vec<Map2d<f64>>> {
    let mut rng = Pcg64Mcg::from_entropy();
    let sampled = sample_observed_placements(state, None, sample_count, &mut rng)?;

    ensure!(sampled.all_count > 0, "no_valid_configuration");

    let mut probabilities = vec![];

    // 各アイテムについて、アイテムを置いた回数をカウントする
    for flag in 0..(1 << GameState::ITEM_GROUP_COUNT) {
        let prob = calc_probabilities(
            state,
            flag,
            sampled.sampled_count,
            &sampled.sampled_item_counts,
        );
        probabilities.push(prob);
    }

    Ok(probabilities)
}

pub fn sample_one_placement(state: &GameState, rng: &mut impl Rng) -> Result<Vec<Placement>> {
    let sampled = sample_top_left_counts(state, None, None, 1, rng)?;
    ensure!(sampled.all_count > 0, "no_valid_configuration");
    Ok(sampled.top_left_counts.to_placements())
}

pub fn calc_probabilities(
    state: &GameState,
    flag: u32,
    sampled_count: u64,
    sampled_item_counts: &[Map2d<u64>],
) -> Map2d<f64> {
    let mut counts = Map2d::new_with(0u64, GameState::WIDTH, GameState::HEIGHT);

    // 最初から置かれているもの
    for placements in state.placed_items.iter() {
        if flag & (1 << placements.item.item_index()) == 0 {
            continue;
        }

        let r0 = placements.coord.row;
        let c0 = placements.coord.col;
        let r1 = r0 + placements.item.height();
        let c1 = c0 + placements.item.width();

        for row in r0..r1 {
            for col in c0..c1 {
                counts[Coord::new(row, col)] += sampled_count;
            }
        }
    }

    for (item_index, item_counts) in sampled_item_counts
        .iter()
        .enumerate()
        .take(GameState::ITEM_GROUP_COUNT)
    {
        if flag & (1 << item_index) == 0 {
            continue;
        }

        for row in 0..GameState::HEIGHT {
            for col in 0..GameState::WIDTH {
                let coord = Coord::new(row, col);
                counts[coord] += item_counts[coord];
            }
        }
    }

    let mut prob = Map2d::new_with(0.0, GameState::WIDTH, GameState::HEIGHT);

    for row in 0..GameState::HEIGHT {
        for col in 0..GameState::WIDTH {
            prob[Coord::new(row, col)] = counts[Coord::new(row, col)] as f64 / sampled_count as f64;
        }
    }
    prob
}

/// `item_index x rotated(0/1) x (row, col)` の左上配置出現回数。
/// 復元中はこの頻度だけを集計し、最後に盤面セル占有カウントへ一括展開する。
struct TopLeftCounts {
    counts: Vec<[Map2d<u64>; 2]>,
}

impl TopLeftCounts {
    fn new() -> Self {
        let counts = (0..GameState::ITEM_GROUP_COUNT)
            .map(|_| {
                [
                    Map2d::new_with(0u64, GameState::WIDTH, GameState::HEIGHT),
                    Map2d::new_with(0u64, GameState::WIDTH, GameState::HEIGHT),
                ]
            })
            .collect();
        Self { counts }
    }

    fn add(&mut self, placement: &Placement, weight: u64) {
        let rotate_idx = if placement.is_rotated { 1 } else { 0 };
        self.counts[placement.item_index][rotate_idx][placement.coord] += weight;
    }

    fn to_item_counts(&self, state: &GameState) -> Vec<Map2d<u64>> {
        let mut sampled_item_counts =
            vec![
                Map2d::new_with(0u64, GameState::WIDTH, GameState::HEIGHT);
                GameState::ITEM_GROUP_COUNT
            ];

        for (item_index, item_counts) in sampled_item_counts
            .iter_mut()
            .enumerate()
            .take(GameState::ITEM_GROUP_COUNT)
        {
            for rotate_idx in 0..2 {
                let item = state.remaining_items[item_index].item;
                let item = if rotate_idx == 1 {
                    item.rotate().unwrap_or(item)
                } else {
                    item
                };

                for row in 0..GameState::HEIGHT {
                    for col in 0..GameState::WIDTH {
                        let coord = Coord::new(row, col);
                        let count = self.counts[item_index][rotate_idx][coord];
                        if count == 0 {
                            continue;
                        }

                        let r1 = row + item.height();
                        let c1 = col + item.width();
                        for r in row..r1 {
                            for c in col..c1 {
                                item_counts[Coord::new(r, c)] += count;
                            }
                        }
                    }
                }
            }
        }

        sampled_item_counts
    }

    fn to_placements(&self) -> Vec<Placement> {
        let mut placements = vec![];

        for item_index in 0..GameState::ITEM_GROUP_COUNT {
            for rotate_idx in 0..2 {
                let is_rotated = rotate_idx == 1;
                for row in 0..GameState::HEIGHT {
                    for col in 0..GameState::WIDTH {
                        let coord = Coord::new(row, col);
                        let count = self.counts[item_index][rotate_idx][coord];
                        for _ in 0..count {
                            placements.push(Placement::new(coord, item_index, is_rotated));
                        }
                    }
                }
            }
        }

        placements
    }
}

pub fn sample_placements(
    state: &GameState,
    sample_count: u64,
    rng: &mut impl Rng,
) -> SamplePlacementsResult {
    sample_observed_placements(state, None, sample_count, rng)
        .expect("configuration_count_overflow")
}

/// Typed clues constrain entire candidate rectangles; they do not consume items.
/// The optional map is row-major, and must have WIDTH * HEIGHT entries.
pub(crate) fn sample_observed_placements(
    state: &GameState,
    hits: Option<&[Option<usize>]>,
    sample_count: u64,
    rng: &mut impl Rng,
) -> Result<SamplePlacementsResult> {
    sample_constrained_placements(state, hits, None, sample_count, rng)
}

/// Snapshot constraints filter candidate rectangles before frontier transitions.
pub(crate) fn sample_constrained_placements(
    state: &GameState,
    hits: Option<&[Option<usize>]>,
    constraints: Option<&[PlacementConstraint]>,
    sample_count: u64,
    rng: &mut impl Rng,
) -> Result<SamplePlacementsResult> {
    let sampled = sample_top_left_counts(state, hits, constraints, sample_count, rng)?;
    let sampled_item_counts = sampled.top_left_counts.to_item_counts(state);

    Ok(SamplePlacementsResult {
        all_count: sampled.all_count,
        sampled_count: sampled.sampled_count,
        sampled_item_counts,
    })
}

struct TopLeftSampleResult {
    all_count: u64,
    sampled_count: u64,
    top_left_counts: TopLeftCounts,
}

fn sample_top_left_counts(
    state: &GameState,
    hits: Option<&[Option<usize>]>,
    constraints: Option<&[PlacementConstraint]>,
    sample_count: u64,
    rng: &mut impl Rng,
) -> Result<TopLeftSampleResult> {
    let (layouts, history) = count_layouts(state, hits, constraints)?;
    let mut top_left_counts = TopLeftCounts::new();
    let sampled_count = layouts.ways.min(sample_count);
    for i in 0..sampled_count {
        let rank = if layouts.ways <= sample_count {
            i
        } else {
            rng.gen_range(0..layouts.ways)
        };
        layouts.record(rank, &history, &mut top_left_counts);
    }
    Ok(TopLeftSampleResult {
        all_count: layouts.ways,
        sampled_count,
        top_left_counts,
    })
}

// Scan column-major, preserving the original transition order. Counts and
// histories are checked even for intermediate states that cannot reach the end.
fn count_layouts(
    state: &GameState,
    hits: Option<&[Option<usize>]>,
    constraints: Option<&[PlacementConstraint]>,
) -> Result<(Paths, Vec<Branch>)> {
    const CELLS: usize = GameState::WIDTH * GameState::HEIGHT;
    let target = state.remaining_items.map(|group| group.count);
    let mut layers = vec![BTreeMap::new(); CELLS + 1];
    let mut history = Vec::new();
    layers[0].insert(
        ([0usize; 3], 0),
        Paths {
            ways: 1,
            head: None,
        },
    );

    for pos in 0..CELLS {
        let (row, col) = (pos % GameState::HEIGHT, pos / GameState::HEIGHT);
        let coord = Coord::new(row, col);
        // Bounds, pixels, typed hits and constrained footprints depend on
        // the proposed rectangle only, not on every path reaching this cell.
        let mut legal = Vec::new();
        for (i, group) in state.remaining_items.iter().enumerate() {
            if group.count == 0 {
                continue;
            }
            for (rotated, item) in [(false, Some(group.item)), (true, group.item.rotate())] {
                let Some(item) = item else {
                    continue;
                };
                let end = item.bottom_right(coord);
                if end.row > GameState::HEIGHT
                    || end.col > GameState::WIDTH
                    || state.has_occupied(coord, end)
                    || state.has_vacant(coord, end)
                {
                    continue;
                }
                let rect = GridPlacement {
                    x: col,
                    y: row,
                    width: item.width(),
                    height: item.height(),
                };
                if constraints.is_some_and(|rules| {
                    rules.iter().any(|rule| {
                        rect.contains(rule.anchor)
                            && (rule.item_index != i || !rule.placements.contains(&rect))
                    })
                }) {
                    continue;
                }
                if hits.is_some_and(|map| {
                    (row..end.row).any(|r| {
                        (col..end.col)
                            .any(|c| map[r * GameState::WIDTH + c].is_some_and(|hit| hit != i))
                    })
                }) {
                    continue;
                }
                legal.push((i, rotated, item));
            }
        }
        let hit = hits.is_some_and(|map| map[row * GameState::WIDTH + col].is_some());
        // All successors are later scan positions. Retire the current layer
        // immediately instead of keeping dense tables for all 45 positions.
        for ((counts, bits), paths) in std::mem::take(&mut layers[pos]) {
            for &(i, rotated, item) in &legal {
                if counts[i] >= target[i] {
                    continue;
                }
                let Some(next_bits) = fill_w_if_placeable::<BITS_PER_ROW>(bits, row, item) else {
                    continue;
                };
                let mut next_counts = counts;
                next_counts[i] += 1;
                layers[pos + item.height()]
                    .entry((next_counts, next_bits))
                    .or_default()
                    .extend(
                        paths,
                        Some((row as u8, col as u8, i as u8, rotated)),
                        &mut history,
                    )?;
            }
            // A hit may be skipped only if an earlier rectangle covers it.
            if !hit || get_w::<BITS_PER_ROW>(bits, row) != 0 {
                let next_bits = dec_w::<BITS_PER_ROW>(bits, row);
                layers[pos + 1]
                    .entry((counts, next_bits))
                    .or_default()
                    .extend(paths, None, &mut history)?;
            }
        }
    }
    Ok((
        layers[CELLS].remove(&(target, 0)).unwrap_or_default(),
        history,
    ))
}

fn add_count(target: &mut u64, amount: u64) -> Result<()> {
    *target = target
        .checked_add(amount)
        .ok_or_else(|| anyhow!("configuration_count_overflow"))?;
    Ok(())
}

pub struct SamplePlacementsResult {
    pub all_count: u64,
    pub sampled_count: u64,
    pub sampled_item_counts: Vec<Map2d<u64>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub coord: Coord,
    pub item_index: usize,
    pub is_rotated: bool,
}

impl Placement {
    pub fn new(coord: Coord, item_index: usize, is_rotated: bool) -> Self {
        Self {
            coord,
            item_index,
            is_rotated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        grid::Map2d,
        problem::{Item, ItemGroup},
    };

    #[test]
    fn every_rank_is_one_distinct_layout_even_with_unequal_branch_weights() {
        let mut blocked = Map2d::new_with(true, GameState::WIDTH, GameState::HEIGHT);
        for row in 0..2 {
            for col in 0..3 {
                blocked[Coord::new(row, col)] = false;
            }
        }
        let state = GameState::new(
            blocked,
            [
                ItemGroup::new(Item::new(1, 2, 0), 1),
                ItemGroup::new(Item::new(1, 1, 1), 1),
                ItemGroup::new(Item::new(1, 1, 2), 0),
            ],
            vec![],
        );
        let (paths, history) = count_layouts(&state, None, None).unwrap();
        // 4 horizontal and 3 vertical placements, each leaving 4 free cells.
        assert_eq!(paths.ways, 28);
        let mut seen = std::collections::BTreeSet::new();
        for rank in 0..paths.ways {
            let mut counts = TopLeftCounts::new();
            paths.record(rank, &history, &mut counts);
            let placements = counts.to_placements();
            assert_eq!(placements.len(), 2);
            let (a, b) = (placements[0], placements[1]);
            assert_eq!((a.item_index, b.item_index), (0, 1));
            let other = Coord::new(
                a.coord.row + usize::from(a.is_rotated),
                a.coord.col + usize::from(!a.is_rotated),
            );
            assert!(other.row < 2 && other.col < 3 && b.coord.row < 2 && b.coord.col < 3);
            assert!(b.coord != a.coord && b.coord != other);
            assert!(seen.insert((a.coord, other, b.coord)));
        }
    }

    #[test]
    fn count_overflow_returns_error_without_wrapping() {
        let mut count = u64::MAX;
        assert_eq!(
            add_count(&mut count, 1).unwrap_err().to_string(),
            "configuration_count_overflow"
        );
        assert_eq!(count, u64::MAX);
    }

    fn calc_count(state: &GameState) -> u64 {
        let mut rng = Pcg64Mcg::from_entropy();
        sample_placements(state, 10000, &mut rng).all_count
    }

    #[test]
    fn test_calc_count() {
        let open_map = Map2d::new_with(false, GameState::WIDTH, GameState::HEIGHT);

        let remaining_items = [
            ItemGroup::new(Item::new(3, 2, 0), 1),
            ItemGroup::new(Item::new(1, 3, 1), 3),
            ItemGroup::new(Item::new(2, 1, 2), 5),
        ];
        let placed_items = vec![];

        let state = GameState::new(open_map, remaining_items, placed_items);

        assert_eq!(calc_count(&state), 93072764854);
    }

    #[test]
    fn test_calc_count_with_vacant() {
        let mut open_map = Map2d::new_with(false, GameState::WIDTH, GameState::HEIGHT);
        open_map[Coord::new(2, 1)] = true;

        let remaining_items = [
            ItemGroup::new(Item::new(3, 2, 0), 1),
            ItemGroup::new(Item::new(1, 3, 1), 3),
            ItemGroup::new(Item::new(2, 1, 2), 5),
        ];
        let placed_items = vec![];

        let state = GameState::new(open_map, remaining_items, placed_items);

        assert_eq!(calc_count(&state), 35318372443);
    }
}
