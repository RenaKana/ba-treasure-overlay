//! Separate a shared exposed floor from item ink. A single uniform item is
//! not a floor reference, nor is every non-cover pixel part of the floor.
use super::*;

// Probe just inside each corner: skip the one-pixel grid line, and use a
// median so a stray outline or sparkle cannot set a corner's color.
fn corner_pixel(cell: usize, corner: usize, dx: usize, dy: usize) -> (usize, usize) {
    let edge = |high, d| if high { MATCH_CELL - 2 - d } else { 1 + d };
    (
        cell % COLS * MATCH_CELL + edge(corner & 1 != 0, dx),
        cell / COLS * MATCH_CELL + edge(corner & 2 != 0, dy),
    )
}

fn corner_colors(image: &RgbaImage, cell: usize) -> [[u8; 3]; 4] {
    std::array::from_fn(|corner| {
        let samples: [[u8; 3]; CORNER * CORNER] = std::array::from_fn(|i| {
            let (x, y) = corner_pixel(cell, corner, i % CORNER, i / CORNER);
            rgb(image, x, y)
        });
        std::array::from_fn(|c| {
            let mut channel = samples.map(|s| s[c]);
            channel.sort_unstable();
            channel[channel.len() / 2]
        })
    })
}

// A highlight on a different card can be the same color as the paper.
// Compare the spatial feature too: a nearly constant field connecting at
// least three inset corners, with textured, contrasting ink separate from it.
#[derive(Clone, PartialEq)]
pub(crate) struct Plateau {
    color: [u8; 3],
    exterior: [u32; MATCH_CELL],
    confirmed_paper: bool,
}

impl Plateau {
    pub(super) fn confirm_paper(&mut self, base: [u8; 3]) -> bool {
        self.confirmed_paper = same_shade(self.color, base);
        self.confirmed_paper
    }
}

// A large fragment can hide two or three corners. Look for the most
// frequent *exact* tone, with solid margins on different sides of the
// tile, not just an approximate family of colors on the illustration.
fn paper_mode(sample: impl Fn(usize) -> [u8; 3], cfg: &Config) -> Option<[u8; 3]> {
    const N: usize = MATCH_CELL;
    let mut counts = std::collections::HashMap::new();
    for y in 1..N - 1 {
        for x in 1..N - 1 {
            let p = sample(y * N + x);
            if reliable(p, cfg) && super::super::super::floor::light(p) {
                *counts.entry(p).or_insert(0usize) += 1;
            }
        }
    }
    let (&base, &count) = counts.iter().max_by_key(|(_, n)| **n)?;
    if count < cfg.min_anchor_pixels || counts.values().filter(|&&n| n == count).count() != 1 {
        return None;
    }
    let mut margins = [0; 4];
    for k in 1..N - 1 {
        for (side, i) in [N + k, (N - 2) * N + k, k * N + 1, k * N + N - 2]
            .into_iter()
            .enumerate()
        {
            margins[side] += usize::from(same_shade(sample(i), base));
        }
    }
    (margins.iter().filter(|&&n| n >= CORNER).count() >= 2).then_some(base)
}

// A chain or handle can actually enclose paper. A solid island of the same
// color is not evidence: require the exterior's exact mode plus variations
// within a floor step in all four parts of the source region.
fn paper_in_opening(
    region: &Component,
    width: usize,
    color: [u8; 3],
    sample: impl Fn(usize) -> [u8; 3],
) -> bool {
    let b = region.bounds;
    let mut base = [0usize; 4];
    let mut grain = [0usize; 4];
    for &i in &region.pixels {
        let q =
            usize::from(i % width >= b.x + b.w / 2) + 2 * usize::from(i / width >= b.y + b.h / 2);
        let p = sample(i);
        if p == color {
            base[q] += 1;
        } else if same_shade(p, color) {
            grain[q] += 1;
        }
    }
    base.iter().sum::<usize>() * 2 > region.pixels.len()
        && (0..4).all(|q| base[q] > grain[q] && grain[q] >= CORNER)
}

fn plateau(
    frame: &RgbaImage,
    tile: Rect,
    image: &RgbaImage,
    cell: usize,
    cfg: &Config,
) -> Option<Plateau> {
    const N: usize = MATCH_CELL;
    let corners = corner_colors(image, cell);
    let sample = |i: usize| rgb(image, cell % COLS * N + i % N, cell / COLS * N + i / N);
    let paper = paper_mode(sample, cfg);
    let color = paper.or_else(|| {
        corners
            .iter()
            .find(|&&p| {
                reliable(p, cfg) && corners.iter().filter(|&&q| same_shade(p, q)).count() >= 3
            })
            .copied()
    })?;
    let mut values = Vec::new();
    let mut flat = [false; N * N];
    let mut floor = [false; N * N];
    for i in 0..N * N {
        let p = sample(i);
        let error = distance(p, color);
        flat[i] = same_shade(p, color);
        floor[i] = error <= CORNER_ERROR;
        if error > cfg.mismatch_error && reliable(p, cfg) {
            values.push(p.into_iter().map(f64::from).sum::<f64>() / 3.);
        }
    }
    let (std, varied) = texture(&mut values);
    if values.len() < cfg.min_anchor_pixels
        || !varied
        || std < cfg.min_texture_std
        || !components(&flat, N, N).iter().any(|r| {
            r.pixels.len() >= cfg.min_anchor_pixels
                && (paper.is_some() || corner_votes(&r.pixels).count_ones() >= 3)
        })
    {
        return None;
    }
    // A narrow gap in a chain can disappear at 32 samples per cell.
    // Project the connected exterior from the source; a genuine enclosed
    // island must not disappear just because its color matches the floor.
    let (bx, by) = (tile.x.round() as usize, tile.y.round() as usize);
    let (w, h) = (
        ((tile.x + tile.w).round() as usize) - bx,
        ((tile.y + tile.h).round() as usize) - by,
    );
    let mut native: Vec<_> = (0..w * h)
        .map(|i| distance(rgb(frame, bx + i % w, by + i / w), color) <= CORNER_ERROR)
        .collect();
    let areas = components(&native, w, h);
    native.fill(false);
    // Keep separated exterior wedges. Closed regions need their own evidence.
    // The separator can hide one normalized sample on each edge.
    for region in areas {
        let b = region.bounds;
        let border = |x: usize, len: usize, extent: usize| {
            x * N <= extent || (extent - x - len) * N <= extent
        };
        if border(b.x, b.w, w)
            || border(b.y, b.h, h)
            || (paper.is_some()
                && region.pixels.len() * N * N >= cfg.min_anchor_pixels * w * h
                && paper_in_opening(&region, w, color, |i| rgb(frame, bx + i % w, by + i / w)))
        {
            for i in region.pixels {
                native[i] = true;
            }
        }
    }
    // Match the bilinear RGB sampler. A neighboring floor pixel alone
    // cannot erase a sample: a majority of its weight must be exterior.
    let taps = |v: f64| {
        let base = v.floor() as usize;
        [(base, 1. - v.fract()), (base + 1, v.fract())]
    };
    let connected = |i: usize| {
        let x = tile.x + ((i % N) as f64 + 0.5) * tile.w / N as f64;
        let y = tile.y + ((i / N) as f64 + 0.5) * tile.h / N as f64;
        let mut coverage = 0.;
        for (u, fx) in taps(x) {
            for (v, fy) in taps(y) {
                if (bx..bx + w).contains(&u)
                    && (by..by + h).contains(&v)
                    && native[(v - by) * w + u - bx]
                {
                    coverage += fx * fy;
                }
            }
        }
        coverage > 0.5
    };
    let linked: Vec<_> = (0..N * N).filter(|&i| floor[i] && connected(i)).collect();
    if linked.len() < cfg.min_anchor_pixels
        || (paper.is_none() && corner_votes(&linked).count_ones() < 3)
    {
        return None;
    }
    let mut exterior = [0u32; N];
    for i in linked {
        exterior[i / N] |= 1 << (i % N);
    }
    Some(Plateau {
        color,
        exterior,
        confirmed_paper: false,
    })
}

pub(super) fn plateaus(
    frame: &RgbaImage,
    board: Rect,
    image: &RgbaImage,
    cells: &[String],
    cfg: &Config,
) -> BTreeMap<usize, Plateau> {
    cells
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c.as_str(), "uncertain" | "item0" | "item1" | "item2"))
        .filter_map(|(i, _)| Some((i, plateau(frame, board.cell(i), image, i, cfg)?)))
        .collect()
}

pub(super) fn apply_plateaus(
    image: &mut RgbaImage,
    cells: &[String],
    cards: &[Option<CardTemplate>; 3],
    fields: &BTreeMap<usize, Plateau>,
) {
    for (&cell, field) in fields {
        if cells[cell] != "uncertain"
            || (!field.confirmed_paper && cards.iter().any(Option::is_none))
            || cards
                .iter()
                .flatten()
                .any(|card| card_plateau(card, field.color))
        {
            continue;
        }
        let (x0, y0) = (cell % COLS * MATCH_CELL, cell / COLS * MATCH_CELL);
        for (y, &row) in field.exterior.iter().enumerate() {
            for x in 0..MATCH_CELL {
                if row & (1 << x) != 0 {
                    image.get_pixel_mut((x0 + x) as u32, (y0 + y) as u32)[3] = 0;
                }
            }
        }
    }
}

// A gentle floor gradient can jump between two 32px samples. Only for
// independently paired strips, test the intervening source pixels. Record
// the proof in the input key: identical normalized pixels can hide a new edge.
#[derive(Clone, PartialEq)]
pub(crate) struct FloorBridge {
    cell: usize,
    x: usize,
    y: usize,
    paths: u8,
}

const DIRECTIONS: [(isize, isize); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];

pub(super) fn strip_bridges(
    frame: &RgbaImage,
    board: Rect,
    raster: &RgbaImage,
    mut strips: u64,
) -> Vec<FloorBridge> {
    let mut bridges = Vec::new();
    while strips != 0 {
        let cell = strips.trailing_zeros() as usize;
        strips &= strips - 1;
        let tile = board.cell(cell);
        let (sx, sy) = (tile.w / MATCH_CELL as f64, tile.h / MATCH_CELL as f64);
        if sx.min(sy) < 2. {
            continue;
        }
        let colors = corner_colors(raster, cell);
        let floor = std::array::from_fn(|c| {
            (colors.iter().map(|p| u32::from(p[c])).sum::<u32>() / 4) as u8
        });
        if colors.iter().any(|&p| distance(p, floor) > FLOOR_STEP) {
            continue;
        }
        let (x0, y0) = (cell % COLS * MATCH_CELL, cell / COLS * MATCH_CELL);
        let px = |u: usize| (tile.x + (u as f64 + 0.5) * sx).round() as usize;
        let py = |v: usize| (tile.y + (v as f64 + 0.5) * sy).round() as usize;
        for y in 1..MATCH_CELL - 1 {
            for x in 1..MATCH_CELL - 1 {
                let (i, j) = (x0 + x, y0 + y);
                let center = rgb(raster, i, j);
                let shade = distance(center, floor);
                if shade <= FLOOR_STEP || shade > CORNER_ERROR {
                    continue;
                }
                // A reflection can turn a corner: measure each of the four
                // independent rays, not just a straight horizontal/vertical line.
                let mut paths = 0u8;
                let (ax, ay) = (px(x), py(y));
                for (bit, (dx, dy)) in DIRECTIONS.into_iter().enumerate() {
                    let end = rgb(raster, i.wrapping_add_signed(dx), j.wrapping_add_signed(dy));
                    if distance(end, floor) > FLOOR_STEP {
                        continue;
                    }
                    let length = ax.abs_diff(px(x.wrapping_add_signed(dx)))
                        + ay.abs_diff(py(y.wrapping_add_signed(dy)));
                    let mut last = center;
                    let smooth = (0..=length).all(|k| {
                        let p = rgb(
                            frame,
                            ax.wrapping_add_signed(k as isize * dx),
                            ay.wrapping_add_signed(k as isize * dy),
                        );
                        let ok =
                            distance(last, p) <= FLOOR_STEP && distance(floor, p) <= CORNER_ERROR;
                        last = p;
                        ok
                    });
                    if smooth && distance(last, end) <= FLOOR_STEP {
                        paths |= 1 << bit;
                    }
                }
                if paths.count_ones() >= 2 {
                    bridges.push(FloorBridge {
                        cell,
                        x: i,
                        y: j,
                        paths,
                    });
                }
            }
        }
    }
    bridges
}

fn apply_bridges(image: &mut RgbaImage, cell: usize, bridges: &[FloorBridge]) {
    // Two neighbors must belong to the shared exterior. A bridge cannot
    // seed another: its shade exceeds FLOOR_STEP and its neighbors' do not.
    for b in bridges.iter().filter(|b| b.cell == cell) {
        let exterior = DIRECTIONS.iter().enumerate().filter(|&(bit, &(dx, dy))| {
            b.paths & (1 << bit) != 0
                && image.get_pixel(
                    b.x.wrapping_add_signed(dx) as u32,
                    b.y.wrapping_add_signed(dy) as u32,
                )[3] == 0
        });
        if exterior.count() >= 2 {
            image.get_pixel_mut(b.x as u32, b.y as u32)[3] = 0;
        }
    }
}

// Corners vote only when a majority of the inset samples belongs to this
// same connected component. The bits are TL, TR, BL, BR in scan order.
fn corner_votes(pixels: &[usize]) -> u8 {
    let mut support = [0; 4];
    for &i in pixels {
        let (x, y) = (i % MATCH_CELL, i / MATCH_CELL);
        if (1..=CORNER).contains(&x.min(MATCH_CELL - 1 - x))
            && (1..=CORNER).contains(&y.min(MATCH_CELL - 1 - y))
        {
            support[usize::from(x >= MATCH_CELL / 2) + 2 * usize::from(y >= MATCH_CELL / 2)] += 1;
        }
    }
    support
        .into_iter()
        .enumerate()
        .fold(0, |bits, (corner, n)| {
            bits | (u8::from(n * 2 > CORNER * CORNER) << corner)
        })
}

// A cropped item can split the exterior in two. Accept that topology only
// if the two regions have witnesses on opposite sides and there is actual
// foreground spanning the cell between them, even after removing thin lines.
fn separated_by_ink(
    image: &RgbaImage,
    origin: (usize, usize),
    floor: &[bool],
    a: u8,
    b: u8,
    cfg: &Config,
) -> bool {
    if (a | b).count_ones() < 3 {
        return false;
    }
    let opposite = |side: u8| (a & side == a && b & side == 0) || (a & side == 0 && b & side == b);
    let horizontal = opposite(0b0011); // top / bottom
    let vertical = opposite(0b0101); // left / right
    if !horizontal && !vertical {
        return false;
    }
    let ink: Vec<_> = floor
        .iter()
        .enumerate()
        .map(|(i, &background)| {
            let (x, y) = (origin.0 + i % MATCH_CELL, origin.1 + i / MATCH_CELL);
            !background && is_foreground(image, x, y, rgb(image, x, y), cfg)
        })
        .collect();
    let core = morph(&ink, MATCH_CELL, MATCH_CELL, false);
    components(&core, MATCH_CELL, MATCH_CELL).iter().any(|c| {
        let r = c.bounds;
        let spans = |start: usize, size: usize| start <= 1 && start + size >= MATCH_CELL - 1;
        c.pixels.len() >= cfg.min_anchor_pixels
            && ((horizontal && spans(r.x, r.w)) || (vertical && spans(r.y, r.h)))
    })
}

// Bin the observed ink once for all exposed cells. Bounds only skip impossible
// bins; an occupied bin alone is not a match. Use RMS here so a large color
// change on one channel cannot pass as a white highlight on a different card.
struct InkBin {
    lo: [u8; 3],
    hi: [u8; 3],
    pixels: Vec<[u8; 3]>,
}

struct CardInk(Vec<InkBin>);

impl CardInk {
    fn from_cards(cards: &[Option<CardTemplate>; 3]) -> Option<Self> {
        let [Some(a), Some(b), Some(c)] = cards else {
            return None;
        };
        let mut index = [0usize; 16 * 16 * 16];
        let mut bins = Vec::new();
        for card in [a, b, c] {
            for (i, &ink) in card.mask.iter().enumerate() {
                if !ink {
                    continue;
                }
                let p = rgb(&card.image, i % CARD_W, i / CARD_W);
                let k = p.into_iter().fold(0, |v, x| v * 16 + usize::from(x / 16));
                if index[k] == 0 {
                    bins.push(InkBin {
                        lo: p,
                        hi: p,
                        pixels: Vec::new(),
                    });
                    index[k] = bins.len();
                }
                let bin = &mut bins[index[k] - 1];
                for (j, channel) in p.into_iter().enumerate() {
                    bin.lo[j] = bin.lo[j].min(channel);
                    bin.hi[j] = bin.hi[j].max(channel);
                }
                bin.pixels.push(p);
            }
        }
        Some(Self(bins))
    }

    fn contains(&self, p: [u8; 3]) -> bool {
        const LIMIT: u32 = (3.0 * CORNER_ERROR * CORNER_ERROR) as u32;
        self.any_near(p, |q| {
            (0..3)
                .map(|j| u32::from(p[j].abs_diff(q[j])).pow(2))
                .sum::<u32>()
                <= LIMIT
        })
    }

    fn any_near(&self, p: [u8; 3], near: impl Fn([u8; 3]) -> bool) -> bool {
        self.0.iter().any(|bin| {
            let closest = std::array::from_fn(|j| p[j].clamp(bin.lo[j], bin.hi[j]));
            near(closest) && bin.pixels.iter().copied().any(&near)
        })
    }
}

// A print can touch an item without being part of it. Check runs bracketed
// by two known exterior pixels. Every shade in the run must recur on this
// tile's connected floor and be distinct from the ink of all three cards.
fn mark_printed_shades(
    image: &mut RgbaImage,
    cell: usize,
    reference: [u8; 3],
    ink: &CardInk,
    cfg: &Config,
) {
    const N: usize = MATCH_CELL;
    let (x0, y0) = (cell % COLS * N, cell / COLS * N);
    let color = |i: usize| rgb(image, x0 + i % N, y0 + i / N);
    let mut outside = [false; N * N];
    let mut palette = Vec::new();
    let mut distinct = 0;
    for (i, exterior) in outside.iter_mut().enumerate() {
        let (x, y) = (i % N, i / N);
        let edge = x.min(y).min(N - 1 - x).min(N - 1 - y);
        if edge == 0 {
            continue;
        }
        let p = color(i);
        if image.get_pixel((x0 + x) as u32, (y0 + y) as u32)[3] == 0 {
            *exterior = true;
            palette.push(p);
        } else if edge >= cfg.reliable_border
            && reliable(p, cfg)
            && distance(p, reference) > cfg.mismatch_error
        {
            distinct += 1;
        }
    }
    if distinct < cfg.min_anchor_pixels || palette.len() < cfg.min_anchor_pixels {
        return;
    }
    // A single floor-colored pixel is not a palette. Require at least a
    // corner row of supporting samples within one floor step on EACH channel.
    let repeated_shade = |i| {
        let p = color(i);
        let near = |q: [u8; 3]| (0..3).all(|c| f64::from(p[c].abs_diff(q[c])) <= FLOOR_STEP);
        palette
            .iter()
            .copied()
            .filter(|&q| near(q))
            .nth(CORNER - 1)
            .is_some()
            && !ink.any_near(p, near)
    };
    // Both directions must use the original exterior, never a newly marked run.
    let mut remove = [false; N * N];
    for vertical in [false, true] {
        for line in 1..N - 1 {
            let at = |k: usize| if vertical { k * N + line } else { line * N + k };
            let mut start = None;
            for k in 1..N - 1 {
                if !outside[at(k)] {
                    continue;
                }
                if let Some(first) = start {
                    if (first..k).all(|j| repeated_shade(at(j))) {
                        for j in first..k {
                            remove[at(j)] = true;
                        }
                    }
                }
                start = Some(k + 1);
            }
        }
    }
    for (i, marked) in remove.into_iter().enumerate() {
        if marked {
            image.get_pixel_mut((x0 + i % N) as u32, (y0 + i / N) as u32)[3] = 0;
        }
    }
}

// Spikes and off-center strips can split the floor into several wedges,
// none of which reach three corners. Require positive textured card ink
// inside the cell as well as a coherent non-ink band just inside the grid.
// A printed floor can have both a light and a shadow tone.
fn mark_textured_floor(image: &mut RgbaImage, cell: usize, ink: &CardInk, cfg: &Config) -> bool {
    let (x0, y0) = (cell % COLS * MATCH_CELL, cell / COLS * MATCH_CELL);
    let color = |i: usize| rgb(image, x0 + i % MATCH_CELL, y0 + i / MATCH_CELL);
    let edge = |i: usize| {
        let (x, y) = (i % MATCH_CELL, i / MATCH_CELL);
        x.min(y).min(MATCH_CELL - 1 - x).min(MATCH_CELL - 1 - y)
    };
    let rim = |i| (1..=CORNER).contains(&edge(i));
    let mut samples = Vec::new();
    let (mut n, mut sum, mut sq) = (0usize, 0., 0.);
    let mut floor = [false; MATCH_CELL * MATCH_CELL];
    for (i, bg) in floor.iter_mut().enumerate() {
        let p = color(i);
        *bg = !ink.contains(p);
        if !reliable(p, cfg) {
            continue;
        }
        if *bg && rim(i) {
            samples.push(p);
        } else if !*bg && edge(i) >= cfg.reliable_border {
            let value = p.into_iter().map(f64::from).sum::<f64>() / 3.;
            n += 1;
            sum += value;
            sq += value * value;
        }
    }
    if n < cfg.min_anchor_pixels
        || samples.len() < MATCH_CELL
        || sq / n as f64 - (sum / n as f64).powi(2) < cfg.min_texture_std.powi(2)
    {
        return false;
    }
    let median = |slice: &mut [[u8; 3]]| {
        std::array::from_fn(|k| {
            let mid = slice.len() / 2;
            slice.select_nth_unstable_by_key(mid, |p| p[k]).1[k]
        })
    };
    let mid = samples.len() / 2;
    samples.select_nth_unstable_by_key(mid, |p| p.iter().map(|&v| u16::from(v)).sum::<u16>());
    let (dark, light) = samples.split_at_mut(mid);
    let (a, b) = (median(dark), median(light));
    if distance(a, b) > cfg.mismatch_error || ink.contains(a) || ink.contains(b) {
        return false;
    }
    let deviation = |p| distance(p, a).min(distance(p, b));
    if samples
        .iter()
        .filter(|&&p| deviation(p) <= CORNER_ERROR)
        .count()
        * 2
        <= samples.len()
    {
        return false;
    }
    // Each suppressed pixel must independently miss ALL card colors. The
    // two medians by themselves cannot erase pixels, even on the boundary.
    let mut witness = [false; MATCH_CELL * MATCH_CELL];
    for (i, bg) in floor.iter_mut().enumerate() {
        if *bg {
            let error = deviation(color(i));
            *bg = error <= cfg.mismatch_error;
            witness[i] = rim(i) && error <= CORNER_ERROR;
        }
    }
    let mut changed = false;
    for region in components(&floor, MATCH_CELL, MATCH_CELL) {
        if !region.pixels.iter().any(|&i| witness[i]) {
            continue;
        }
        for i in region.pixels {
            image.get_pixel_mut((x0 + i % MATCH_CELL) as u32, (y0 + i / MATCH_CELL) as u32)[3] = 0;
        }
        changed = true;
    }
    changed
}

// In a first reveal there may be no second exposed cell. Use the independent
// card cutouts instead. A floor sample is eligible only if its entire color
// neighborhood is disjoint from the ink neighborhoods of ALL three cards.
// Distances are RGB mean absolute errors, so twice the radius suffices.
fn mark_distinct_floor(
    image: &mut RgbaImage,
    cell: usize,
    colors: &[[u8; 3]; 4],
    cards: &[Option<CardTemplate>; 3],
    cfg: &Config,
) -> bool {
    let [Some(a), Some(b), Some(c)] = cards else {
        return false;
    };
    let mut palette = Vec::with_capacity(4);
    for &color in colors {
        if reliable(color, cfg)
            && [a, b, c].iter().all(|card| {
                card.mask.iter().enumerate().all(|(i, &ink)| {
                    !ink || distance(rgb(&card.image, i % CARD_W, i / CARD_W), color)
                        > 2.0 * CORNER_ERROR
                })
            })
        {
            palette.push(color);
        }
    }
    // Reject unrelated colors even if they touch several corners.
    if palette.len() < 3
        || palette
            .iter()
            .any(|&p| palette.iter().any(|&q| distance(p, q) > 2.0 * CORNER_ERROR))
    {
        return false;
    }
    let (x0, y0) = (cell % COLS * MATCH_CELL, cell / COLS * MATCH_CELL);
    let mask: Vec<_> = (0..MATCH_CELL * MATCH_CELL)
        .map(|i| {
            let p = rgb(image, x0 + i % MATCH_CELL, y0 + i / MATCH_CELL);
            palette.iter().any(|&q| distance(p, q) <= CORNER_ERROR)
        })
        .collect();
    let mut exterior = Vec::new();
    for region in components(&mask, MATCH_CELL, MATCH_CELL) {
        let votes = corner_votes(&region.pixels);
        if votes.count_ones() >= 3 {
            exterior.clear();
            exterior.push((votes, region.pixels));
            break;
        }
        if votes != 0 {
            exterior.push((votes, region.pixels));
        }
    }
    let supported = match exterior.as_slice() {
        [(votes, _)] => votes.count_ones() >= 3,
        [(a, _), (b, _)] => separated_by_ink(image, (x0, y0), &mask, *a, *b, cfg),
        _ => false,
    };
    let removed: usize = exterior.iter().map(|(_, pixels)| pixels.len()).sum();
    if !supported || mask.len() - removed < cfg.min_anchor_pixels {
        return false;
    }
    // Never suppress an enclosed island or modify the RGB used for forward matching.
    for (_, pixels) in exterior {
        for i in pixels {
            image.get_pixel_mut((x0 + i % MATCH_CELL) as u32, (y0 + i / MATCH_CELL) as u32)[3] = 0;
        }
    }
    true
}

pub(super) fn mark(
    image: &mut RgbaImage,
    cells: &[String],
    shapes: &[[u32; 2]],
    cards: &[Option<CardTemplate>; 3],
    cfg: &Config,
    bridges: &[FloorBridge],
) {
    if !cells.iter().any(|c| c == "uncertain") {
        return;
    }
    let corners: Vec<_> = cells
        .iter()
        .enumerate()
        .filter(|(_, cell)| cell.as_str() != "unknown")
        .map(|(cell, _)| (cell, corner_colors(image, cell)))
        .collect();
    // Demand support in separated corners and in another observed cell:
    // a lone cutout, even a low-saturation one, cannot teach itself away.
    let mut best = None;
    let mut best_support = 0;
    for reference in corners.iter().flat_map(|(_, c)| c) {
        let mut support = 0;
        let mut witnesses = Vec::new();
        let mut diagonal = false;
        for (cell, colors) in &corners {
            let matches = colors.map(|c| distance(c, *reference) <= CORNER_ERROR);
            let count = matches.iter().filter(|&&v| v).count();
            if count >= 2 {
                witnesses.push(*cell);
                support += count;
                diagonal |= (matches[0] && matches[3]) || (matches[1] && matches[2]);
            }
        }
        // Adjacent tiles of the same large, pale object are not independent.
        // The two witnesses need an empty tile or separation beyond any item.
        if diagonal
            && support > best_support
            && witnesses.iter().enumerate().any(|(i, &a)| {
                witnesses[i + 1..].iter().any(|&b| {
                    let dx = (a % COLS).abs_diff(b % COLS) as u32;
                    let dy = (a / COLS).abs_diff(b / COLS) as u32;
                    cells[a] == "empty"
                        || cells[b] == "empty"
                        || (!shapes.is_empty()
                            && shapes.iter().all(|&[w, h]| {
                                w > 0 && h > 0 && (dx >= w || dy >= h) && (dx >= h || dy >= w)
                            }))
                })
            })
        {
            best_support = support;
            best = Some(*reference);
        }
    }
    let shared = best.filter(|p| reliable(*p, cfg));
    let ink = CardInk::from_cards(cards);
    for (cell, colors) in corners {
        if cells[cell] == "uncertain"
            && ink
                .as_ref()
                .is_some_and(|ink| mark_textured_floor(image, cell, ink, cfg))
        {
            continue;
        }
        if cells[cell] == "uncertain" && mark_distinct_floor(image, cell, &colors, cards, cfg) {
            continue;
        }
        let Some(reference) = shared else { continue };
        let (x0, y0) = (cell % COLS * MATCH_CELL, cell / COLS * MATCH_CELL);
        let mut queue = VecDeque::new();
        for corner in 0..4 {
            for dy in 0..CORNER {
                for dx in 0..CORNER {
                    let (x, y) = corner_pixel(cell, corner, dx, dy);
                    if distance(rgb(image, x, y), reference) <= CORNER_ERROR {
                        image.get_pixel_mut(x as u32, y as u32)[3] = 0;
                        queue.push_back((x, y));
                    }
                }
            }
        }
        while let Some((x, y)) = queue.pop_front() {
            let current = rgb(image, x, y);
            for (nx, ny) in [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ] {
                if nx < x0 || ny < y0 || nx >= x0 + MATCH_CELL || ny >= y0 + MATCH_CELL {
                    continue;
                }
                let pixel = image.get_pixel(nx as u32, ny as u32);
                if pixel[3] == 0 {
                    continue;
                }
                let next = [pixel[0], pixel[1], pixel[2]];
                // Cross neither a real item outline nor an unbounded gradient.
                if distance(current, next) <= FLOOR_STEP && distance(reference, next) <= 20.0 {
                    image.get_pixel_mut(nx as u32, ny as u32)[3] = 0;
                    queue.push_back((nx, ny));
                }
            }
        }
        if cells[cell] == "uncertain" {
            if let Some(ink) = &ink {
                mark_printed_shades(image, cell, reference, ink, cfg);
            }
        }
        apply_bridges(image, cell, bridges);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_floor_requires_native_continuity_and_two_exterior_neighbors() {
        let side = MATCH_CELL * 4;
        let board = Rect {
            x: 0.,
            y: 0.,
            w: (COLS * side) as f64,
            h: (ROWS * side) as f64,
        };
        let floor = Rgba([180, 160, 120, 255]);
        let mut frame = RgbaImage::from_pixel(board.w as u32, board.h as u32, floor);
        // Each sample skips three source pixels. A gradual reflection is
        // continuous horizontally; its vertical edges are sharp.
        for x in 38u32..=46 {
            let lift = (4 - x.abs_diff(42)) as u8 * 2;
            frame.put_pixel(x, 42, Rgba([180 + lift, 160 + lift, 120 + lift, 255]));
        }
        let raster = read_board(&frame, board, MATCH_CELL);
        assert!(strip_bridges(&frame, board, &raster, 0).is_empty());
        let proof = strip_bridges(&frame, board, &raster, 1);
        let mut image = raster.clone();
        image.get_pixel_mut(9, 10)[3] = 0;
        apply_bridges(&mut image, 0, &proof);
        assert_eq!(image.get_pixel(10, 10)[3], 255);
        image.get_pixel_mut(11, 10)[3] = 0;
        apply_bridges(&mut image, 0, &proof);
        assert_eq!(image.get_pixel(10, 10).0, [188, 168, 128, 0]);

        // A real edge between sample centers changes the proof, not the
        // 32px raster. It must be visible to memoization and tracking.
        frame.put_pixel(41, 42, Rgba([50, 30, 20, 255]));
        assert_eq!(read_board(&frame, board, MATCH_CELL), raster);
        assert!(strip_bridges(&frame, board, &raster, 1).is_empty());
    }

    fn solid_cutout(ink: Rgba<u8>) -> CardTemplate {
        let mut card =
            RgbaImage::from_pixel(CARD_W as u32, CARD_H as u32, Rgba([47, 75, 119, 255]));
        for y in 25..90 {
            for x in 30..119 {
                card.put_pixel(x, y, ink);
            }
        }
        extract(card).unwrap()
    }

    #[test]
    fn only_source_connected_floor_can_pass_through_a_subsample_gap() {
        let value: serde_json::Value = serde_json::from_str(include_str!("config.json")).unwrap();
        let cfg: Config = serde_json::from_value(value["matching"].clone()).unwrap();
        let side = MATCH_CELL * 4;
        let board = Rect {
            x: 0.,
            y: 0.,
            w: (side * COLS) as f64,
            h: (side * ROWS) as f64,
        };
        let ground = Rgba([198, 145, 174, 255]);
        let ink = [Rgba([49, 40, 46, 255]), Rgba([112, 82, 91, 255])];
        let mut frame = RgbaImage::from_pixel(board.w as u32, board.h as u32, ground);
        for y in 32..96 {
            for x in 32..96 {
                if !(44..84).contains(&x) || !(44..84).contains(&y) {
                    frame.put_pixel(x, y, ink[((x / 4 + y / 4) % 2) as usize]);
                }
            }
        }
        let raster = read_board(&frame, board, MATCH_CELL);
        let mut cells = vec!["unknown".to_string(); COLS * ROWS];
        cells[0] = "uncertain".into();
        let closed = plateaus(&frame, board, &raster, &cells, &cfg);
        // The raster samples x=62,66, never the connecting column at 64.
        for y in 32..44 {
            frame.put_pixel(64, y, ground);
        }
        assert_eq!(read_board(&frame, board, MATCH_CELL), raster);
        let opened = plateaus(&frame, board, &raster, &cells, &cfg);
        assert!(closed != opened);
        let mut cards = [Some(solid_cutout(ink[0])), Some(solid_cutout(ink[1])), None];
        let mut test = raster.clone();
        apply_plateaus(&mut test, &cells, &cards, &opened);
        assert_eq!(test, raster);
        // A flat field on even one card vetoes the entire mask.
        cards[2] = Some(solid_cutout(ground));
        apply_plateaus(&mut test, &cells, &cards, &opened);
        assert_eq!(test, raster);
        cards[2] = Some(solid_cutout(ink[0]));
        apply_plateaus(&mut test, &cells, &cards, &closed);
        assert_eq!(test.get_pixel(4, 4)[3], 0);
        assert_eq!(*test.get_pixel(16, 16), ground);
        apply_plateaus(&mut test, &cells, &cards, &opened);
        assert_eq!(test.get_pixel(16, 16)[3], 0);
        assert_eq!(test.get_pixel(8, 8), raster.get_pixel(8, 8));
    }

    #[test]
    fn print_needs_repetition_two_exterior_ends_and_no_card_ink() {
        let value: serde_json::Value = serde_json::from_str(include_str!("config.json")).unwrap();
        let cfg: Config = serde_json::from_value(value["matching"].clone()).unwrap();
        let color = [173, 145, 91];
        let mut image = RgbaImage::from_pixel(32, 32, Rgba([173, 145, 91, 0]));
        let dark = Rgba([66, 43, 19, 255]);
        for y in 8..24 {
            for x in 8..24 {
                image.put_pixel(x, y, dark);
            }
        }
        let ink = CardInk::from_cards(&[
            Some(solid_cutout(dark)),
            Some(solid_cutout(dark)),
            Some(solid_cutout(Rgba([190, 162, 108, 255]))),
        ])
        .unwrap();
        for x in 3..7 {
            image.put_pixel(x, 2, Rgba([190, 162, 108, 0]));
        }
        image.put_pixel(4, 4, Rgba([173, 145, 91, 255])); // repeated, bracketed
        image.put_pixel(5, 5, Rgba([190, 162, 108, 255])); // also on card 3
        image.put_pixel(6, 6, Rgba([167, 139, 85, 255])); // unseen shade
        image.put_pixel(16, 16, Rgba([173, 145, 91, 255])); // inside ink
        image.put_pixel(0, 10, Rgba([173, 145, 91, 255])); // edge
        let original = image.clone();
        mark_printed_shades(&mut image, 0, color, &ink, &cfg);
        let mut expected = original;
        expected.get_pixel_mut(4, 4)[3] = 0;
        assert_eq!(image, expected);
    }

    #[test]
    fn separated_wedges_need_all_cards_and_keep_enclosed_floor_and_ink() {
        let value: serde_json::Value = serde_json::from_str(include_str!("config.json")).unwrap();
        let cfg: Config = serde_json::from_value(value["matching"].clone()).unwrap();
        let floor = Rgba([208, 131, 154, 255]);
        let ink = [Rgba([30, 45, 52, 255]), Rgba([88, 93, 109, 255])];
        let mut cells = vec!["unknown".to_owned(); COLS * ROWS];
        cells[0] = "uncertain".into();
        let mut board = RgbaImage::from_pixel(
            (COLS * MATCH_CELL) as u32,
            (ROWS * MATCH_CELL) as u32,
            floor,
        );
        for y in 0..MATCH_CELL as u32 {
            for x in 0..MATCH_CELL as u32 {
                if (13..=18).contains(&x) || (13..=18).contains(&y) {
                    board.put_pixel(x, y, ink[((x + y) % 2) as usize]);
                }
            }
        }
        board.put_pixel(16, 16, floor);
        // This tiny separate mark matches the third card, not the main cutout.
        let spot = Rgba([189, 148, 158, 255]);
        board.put_pixel(7, 7, spot);
        let mut cards = [Some(solid_cutout(ink[0])), Some(solid_cutout(ink[1])), None];
        let original = board.clone();
        mark(&mut board, &cells, &[[3, 2]], &cards, &cfg, &[]);
        assert_eq!(board, original);
        cards[2] = Some(solid_cutout(spot));
        mark(&mut board, &cells, &[[3, 2]], &cards, &cfg, &[]);
        for (x, y) in [(4, 4), (4, 27), (27, 4), (27, 27)] {
            assert_eq!(board.get_pixel(x, y).0, [208, 131, 154, 0]);
        }
        assert_eq!(*board.get_pixel(7, 7), spot);
        assert_eq!(*board.get_pixel(16, 16), floor);
        assert_eq!(*board.get_pixel(15, 15), ink[0]);
        assert_eq!(*board.get_pixel(33, 6), floor);
    }

    #[test]
    fn first_reveal_requires_three_cards_and_a_connected_exterior() {
        let value: serde_json::Value = serde_json::from_str(include_str!("config.json")).unwrap();
        let cfg: Config = serde_json::from_value(value["matching"].clone()).unwrap();
        // Not blue. Neither the server nor an activity's hue is a precondition.
        let floor = Rgba([208, 131, 154, 255]);
        let ink = Rgba([30, 45, 52, 255]);
        let mut board = RgbaImage::from_pixel(
            (COLS * MATCH_CELL) as u32,
            (ROWS * MATCH_CELL) as u32,
            floor,
        );
        let mut cells = vec!["unknown".to_owned(); COLS * ROWS];
        cells[0] = "uncertain".into();
        let mut cards = [Some(solid_cutout(ink)), Some(solid_cutout(ink)), None];
        let apply = |img: &mut RgbaImage, refs: &[Option<CardTemplate>; 3]| {
            mark(img, &cells, &[[3, 1]], refs, &cfg, &[]);
        };
        for y in 8..24 {
            for x in 8..24 {
                if x == 8 || x == 23 || y == 8 || y == 23 {
                    board.put_pixel(x, y, ink);
                }
            }
        }
        let original = board.clone();
        apply(&mut board, &cards);
        assert_eq!(board, original, "missing reference");
        // Touching color neighborhoods must veto removal, even when only
        // the last candidate could account for these pixels.
        cards[2] = Some(solid_cutout(Rgba([184, 107, 130, 255])));
        apply(&mut board, &cards);
        assert_eq!(board, original, "possible item color");
        cards[2] = Some(solid_cutout(ink));
        let mut divided = board.clone();
        for y in 0..MATCH_CELL as u32 {
            divided.put_pixel(16, y, ink);
        }
        let before = divided.clone();
        apply(&mut divided, &cards);
        assert_eq!(divided, before, "no connected region reaches three corners");
        apply(&mut board, &cards);
        assert_eq!(board.get_pixel(5, 5).0, [208, 131, 154, 0]);
        assert_eq!(*board.get_pixel(8, 12), ink);
        assert_eq!(*board.get_pixel(12, 12), floor, "preserve enclosed colors");
        assert_eq!(*board.get_pixel(MATCH_CELL as u32, 5), floor, "cover");
    }

    #[test]
    fn split_exterior_requires_spanning_ink_and_keeps_enclosed_pixels() {
        let value: serde_json::Value = serde_json::from_str(include_str!("config.json")).unwrap();
        let cfg: Config = serde_json::from_value(value["matching"].clone()).unwrap();
        let ground = Rgba([208, 131, 154, 255]);
        let ink = Rgba([30, 45, 52, 255]);
        let cards = std::array::from_fn(|_| Some(solid_cutout(ink)));
        let mut cells = vec!["unknown".to_owned(); COLS * ROWS];
        cells[0] = "uncertain".into();
        for vertical in [false, true] {
            let mut board = RgbaImage::from_pixel(
                (COLS * MATCH_CELL) as u32,
                (ROWS * MATCH_CELL) as u32,
                ground,
            );
            for t in 0..MATCH_CELL as u32 {
                for w in 9..23 {
                    let (x, y) = if vertical { (w, t) } else { (t, w) };
                    board.put_pixel(x, y, ink);
                }
            }
            board.put_pixel(16, 16, ground);
            // A bright obstruction splits the two regions just as effectively,
            // but interrupts the foreground, so the split cannot be trusted.
            let mut occluded = board.clone();
            for t in 9..23 {
                let (x, y) = if vertical { (t, 12) } else { (12, t) };
                occluded.put_pixel(x, y, Rgba([240, 240, 240, 255]));
            }
            let before = occluded.clone();
            mark(&mut occluded, &cells, &[[4, 1]], &cards, &cfg, &[]);
            assert_eq!(occluded, before);
            mark(&mut board, &cells, &[[4, 1]], &cards, &cfg, &[]);
            assert_eq!(board.get_pixel(4, 4).0, [208, 131, 154, 0]);
            assert_eq!(board.get_pixel(27, 27).0, [208, 131, 154, 0]);
            assert_eq!(*board.get_pixel(12, 12), ink);
            assert_eq!(*board.get_pixel(16, 16), ground);
        }
    }

    #[test]
    fn independent_floor_witnesses_preserve_enclosed_low_saturation_ink() {
        let value: serde_json::Value = serde_json::from_str(include_str!("config.json")).unwrap();
        let cfg: Config = serde_json::from_value(value["matching"].clone()).unwrap();
        let ground = Rgba([165, 176, 174, 255]);
        let mut image = RgbaImage::from_pixel(
            (COLS * MATCH_CELL) as u32,
            (ROWS * MATCH_CELL) as u32,
            ground,
        );
        let mut cells = vec!["unknown".to_owned(); COLS * ROWS];
        cells[0] = "uncertain".into();
        cells[1] = "uncertain".into();
        let shapes = [[3, 1]];
        // Near-neutral artwork actually contains the floor color inside a dark outline.
        for y in 8..24 {
            for x in 8..24 {
                if x == 8 || x == 23 || y == 8 || y == 23 {
                    image.put_pixel(x, y, Rgba([110, 114, 112, 255]));
                }
            }
        }
        let cards = [None, None, None];
        mark(&mut image, &cells, &shapes, &cards, &cfg, &[]);
        assert_eq!(
            image.get_pixel(5, 5)[3],
            255,
            "one item's span cannot teach a background"
        );
        cells[COLS - 1] = "uncertain".into();
        mark(&mut image, &cells, &shapes, &cards, &cfg, &[]);
        assert_eq!(image.get_pixel(5, 5).0, [165, 176, 174, 0]);
        for (x, y) in [(12, 12), (8, 12)] {
            assert!(is_foreground(&image, x, y, rgb(&image, x, y), &cfg));
        }
        assert_eq!(
            image.get_pixel((2 * MATCH_CELL) as u32, 5)[3],
            255,
            "covers never vote"
        );
    }
}
