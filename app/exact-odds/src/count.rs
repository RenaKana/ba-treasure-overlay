//! Factor the board into free-cell masks. All remaining inventories at a
//! given mask travel together, so geometry is tested once, not per layout.
use std::{
    collections::HashMap,
    ops::{AddAssign, Mul},
};

pub const WIDTH: usize = 9;
pub const HEIGHT: usize = 5;
pub const CELLS: usize = WIDTH * HEIGHT;
pub const TYPES: usize = 3;
const BLANK: usize = TYPES;

// Each group has at most 76 distinct rectangles (a rotatable domino) and
// at most seven copies. Even ignoring all overlaps, C(76,7)^3 fits u128.
// A prefix times a suffix on one edge counts a subset of complete layouts.
type Marginal = [[u128; CELLS]; TYPES];
type Layer<N> = HashMap<u64, Box<[N]>>;

#[derive(Clone, Copy)]
pub struct Move {
    pub mask: u64,
    pub group: usize,
}

pub struct Board {
    pub free: u64,
    pub required: u64,
    pub moves: Vec<Move>,
    pub counts: [usize; TYPES],
    pub areas: [usize; TYPES],
}

// Treat every unused square as one more 1x1 "blank" in the inventory.
// A free mask with s bits can only carry stocks of total area s. Give only
// those stocks dense local indices, and precompute their transitions once.
#[derive(Default)]
struct Stock {
    width: usize,
    take: [Vec<(usize, usize)>; TYPES + 1],
}

fn stocks(board: &Board) -> Option<Vec<Stock>> {
    let space = board.free.count_ones() as usize;
    let used: usize = board
        .counts
        .iter()
        .zip(board.areas)
        .map(|(n, a)| n * a)
        .sum();
    let blanks = space.checked_sub(used)?;
    let [a, b, c] = board.counts.map(|n| n + 1);
    let strides = [1, a, a * b, a * b * c];
    let mut table: Vec<Stock> = (0..=space).map(|_| Stock::default()).collect();
    let mut index = Vec::with_capacity(a * b * c * (blanks + 1));

    // Mixed-radix enumeration: removing one piece always refers to an
    // already indexed stock in a smaller area bucket.
    for empty in 0..=blanks {
        for z in 0..c {
            for y in 0..b {
                for x in 0..a {
                    let s = x * board.areas[0] + y * board.areas[1] + z * board.areas[2] + empty;
                    let row = &mut table[s];
                    for (k, n) in [x, y, z, empty].into_iter().enumerate() {
                        if n != 0 {
                            let to = index[index.len() - strides[k]];
                            row.take[k].push((row.width, to));
                        }
                    }
                    index.push(row.width);
                    row.width += 1;
                }
            }
        }
    }
    Some(table)
}

fn first(mask: u64) -> usize {
    (mask.trailing_zeros() as usize).min(CELLS)
}

impl Board {
    pub fn solve(&self) -> Option<(u128, Marginal)> {
        let stock = stocks(self)?;

        // At the first undecided cell, leave a blank or place a rectangle
        // whose top-left corner is here. A typed hit may not be left blank.
        // These choices are disjoint even for multiple identical copies.
        let mut choices: [Vec<(usize, Move)>; CELLS] = std::array::from_fn(|_| Vec::new());
        let mut positions = [0usize; TYPES];
        for (i, &m) in self.moves.iter().enumerate() {
            choices[first(m.mask)].push((i, m));
            positions[m.group] += 1;
        }
        for (pos, list) in choices.iter_mut().enumerate() {
            let bit = 1 << pos;
            if self.required & bit == 0 {
                list.push((
                    self.moves.len(),
                    Move {
                        mask: bit,
                        group: BLANK,
                    },
                ));
            }
        }

        // For a fixed stock, a path chooses j distinct rectangles per type.
        // Maximize C(positions, j) over all j up to the original quantity,
        // ignoring overlap. This also bounds partial counts, not just the root.
        let mut bound = 1u128;
        for (n, quantity) in positions.into_iter().zip(self.counts) {
            if n < quantity {
                return None;
            }
            for j in 0..quantity.min(n / 2) {
                bound = bound * (n - j) as u128 / (j + 1) as u128;
            }
        }
        if bound <= u64::MAX as u128 {
            self.sweep::<u64>(&stock, &choices)
        } else {
            self.sweep::<u128>(&stock, &choices)
        }
    }

    fn sweep<N>(&self, stock: &[Stock], choices: &[Vec<(usize, Move)>]) -> Option<(u128, Marginal)>
    where
        N: Copy + Eq + From<u8> + Into<u128> + AddAssign + Mul<Output = N>,
    {
        let zero = N::from(0);
        let mut layers: [Layer<N>; CELLS + 1] = std::array::from_fn(|_| Layer::new());
        layers[first(self.free)].insert(self.free, Box::new([N::from(1)]));

        // Forward: row[i] = ways to reach this mask with inventory i.
        // Every edge clears the first free bit, so it goes to a later layer.
        for pos in 0..CELLS {
            let (here, later) = layers.split_at_mut(pos + 1);
            for (&free, row) in &here[pos] {
                let source = &stock[free.count_ones() as usize];
                for &(_, m) in &choices[pos] {
                    if free & m.mask != m.mask {
                        continue;
                    }
                    let links = &source.take[m.group];
                    if !links.iter().any(|&(i, _)| row[i] != zero) {
                        continue;
                    }
                    let next = free ^ m.mask;
                    let child = later[first(next) - pos - 1].entry(next).or_insert_with(|| {
                        vec![zero; stock[next.count_ones() as usize].width].into_boxed_slice()
                    });
                    for &(i, j) in links {
                        child[j] += row[i];
                    }
                }
            }
        }

        let last = layers[CELLS].get_mut(&0)?;
        let total = last[0];
        if total == zero {
            return None;
        }
        last[0] = N::from(1);
        let mut uses = vec![zero; self.moves.len()];
        let mut suffix = vec![zero; stock.iter().map(|s| s.width).max().unwrap()];
        // Reverse: all children now hold suffix counts. Multiply by the
        // source prefix to count a rectangle, then reuse the source buffer.
        for pos in (0..CELLS).rev() {
            let (here, later) = layers.split_at_mut(pos + 1);
            for (&free, row) in &mut here[pos] {
                let source = &stock[free.count_ones() as usize];
                let sums = &mut suffix[..source.width];
                sums.fill(zero);
                for &(id, m) in &choices[pos] {
                    if free & m.mask != m.mask {
                        continue;
                    }
                    let next = free ^ m.mask;
                    let Some(child) = later[first(next) - pos - 1].get(&next) else {
                        continue;
                    };
                    let mut included = zero;
                    for &(i, j) in &source.take[m.group] {
                        sums[i] += child[j];
                        included += row[i] * child[j];
                    }
                    if m.group != BLANK {
                        uses[id] += included;
                    }
                }
                row.copy_from_slice(sums);
            }
        }
        debug_assert!(layers[first(self.free)][&self.free][0] == total);

        let mut marginal = [[0; CELLS]; TYPES];
        for (m, n) in self.moves.iter().zip(uses) {
            let mut bits = m.mask;
            while bits != 0 {
                marginal[m.group][first(bits)] += n.into();
                bits &= bits - 1;
            }
        }
        Some((total.into(), marginal))
    }
}
