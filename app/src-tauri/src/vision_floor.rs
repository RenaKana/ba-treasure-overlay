//! Printed boards can expose a tinted surface with broad, almost flat regions.
//! Look for independent paper evidence outside the candidate: margins of
//! completed silhouettes, or the divider above a verified printed grid.
use super::{dynamic, CardTemplate, CompletedObject, Patch, Rect, COLS, PATCH_SIZE};
use image::RgbaImage;
use std::collections::{HashMap, HashSet};

type Color = [u8; 3];

// Medium-error boundary used for both paper continuity and contradictions.
pub(super) const PAPER_EDGE: f64 = 15.;

// Use the same light-surface and saturation limits as the corner model and
// completed silhouette checks. These bounds alone never establish an empty.
pub(super) fn light(p: Color) -> bool {
    p.into_iter().map(u16::from).sum::<u16>() >= 3 * 185
        && p.iter().max().unwrap() - p.iter().min().unwrap() <= 65
}

// A completed sprite is darker than the paper still visible around it.
// Two distinct objects must agree on the exact mode. With only one,
// also require the independent rule on the panel in this frame.
pub(super) fn shared_paper(
    patches: &[Patch],
    objects: &[CompletedObject],
    rule: Option<Color>,
) -> Option<Color> {
    if objects.is_empty() || (objects.len() == 1 && rule.is_none()) {
        return None;
    }
    let mut seen = HashSet::new();
    let mut shared = None;
    for object in objects {
        let mut counts = HashMap::new();
        for y in object.y..object.y + object.height {
            for x in object.x..object.x + object.width {
                let tile = patches.get(y * COLS + x)?;
                for row in tile
                    .rgb
                    .chunks_exact(PATCH_SIZE)
                    .skip(1)
                    .take(PATCH_SIZE - 2)
                {
                    for &p in &row[1..PATCH_SIZE - 1] {
                        if light(p) {
                            *counts.entry(p).or_insert(0usize) += 1;
                        }
                    }
                }
            }
        }
        let Some((base, n)) = counts.iter().max_by_key(|(_, n)| **n) else {
            continue;
        };
        if *n < PATCH_SIZE || counts.values().filter(|v| *v == n).count() != 1 {
            continue;
        }
        if objects.len() == 1 {
            return dynamic::same_shade(*base, rule?).then_some(*base);
        }
        if !seen.insert(*base) {
            if shared.is_some_and(|p| p != *base) {
                return None;
            }
            shared = Some(*base);
        }
    }
    shared
}

// A nearly blank part of the print has no broad shading. It still has a
// repeated paper color and scattered fine grain. Check every quadrant
// independently; neither a flat wash nor a lone bright speck qualifies.
fn fine_grain(patch: &Patch, base: Color) -> bool {
    let mut exact = [0; 4];
    let mut variation = [0; 4];
    for y in 1..PATCH_SIZE - 1 {
        for x in 1..PATCH_SIZE - 1 {
            let p = patch.rgb[y * PATCH_SIZE + x];
            let q = usize::from(x >= PATCH_SIZE / 2) + 2 * usize::from(y >= PATCH_SIZE / 2);
            if p == base {
                exact[q] += 1;
            } else {
                variation[q] += 1;
            }
        }
    }
    (0..4).all(|q| variation[q] > 0 && exact[q] > variation[q])
}

fn plausible(patch: &Patch, paper: Option<Color>) -> bool {
    let mut sum = 0.;
    let mut squares = 0.;
    for y in 1..PATCH_SIZE - 1 {
        for x in 1..PATCH_SIZE - 1 {
            let p = patch.rgb[y * PATCH_SIZE + x];
            if !light(p) {
                return false;
            }
            let l = p.into_iter().map(f64::from).sum::<f64>() / 3.;
            sum += l;
            squares += l * l;
        }
    }
    let n = (PATCH_SIZE - 2).pow(2) as f64;
    let std = (squares / n - (sum / n).powi(2)).sqrt();
    (3.0..22.0).contains(&std) || (std < 3. && paper.is_some_and(|p| fine_grain(patch, p)))
}

// Exclude one grid-line flank, but inspect the original pixels between
// normalized samples: even a very thin colored trace must veto an empty.
fn interior(start: f64, width: f64) -> std::ops::Range<u32> {
    let flank = (width / PATCH_SIZE as f64).round().max(2.);
    (start.ceil() + flank) as u32..((start + width).floor() - flank) as u32
}

fn shades(frame: &RgbaImage, tile: Rect, candidate: bool, colors: &mut HashSet<Color>) -> bool {
    let xs = interior(tile.x, tile.w);
    let ys = interior(tile.y, tile.h);
    let pixel = |x, y| {
        let [r, g, b, _] = frame.get_pixel(x, y).0;
        [r, g, b]
    };
    for y in ys.clone() {
        let mut last = None;
        for x in xs.clone() {
            let p = pixel(x, y);
            if candidate {
                // An abrupt outline made of genuine paper colors is still
                // an edge. Use the ordinary patch medium-error bound.
                let edge = |q| super::dynamic::distance(p, q) > PAPER_EDGE;
                if !light(p) || last.is_some_and(edge) || (y > ys.start && edge(pixel(x, y - 1))) {
                    return false;
                }
            }
            if last != Some(p) && (candidate || light(p)) {
                colors.insert(p);
            }
            last = Some(p);
        }
    }
    !colors.is_empty()
}

// The currency panel spans two columns. Find a continuous rule on a
// lighter backing rather than sampling a fixed coordinate or theme color.
// Keep the search inside the same half-cell band as FrameEvidence.
pub(super) fn divider(frame: &RgbaImage, board: Rect) -> Option<Color> {
    let tile = board.cell(0);
    let flank = (tile.h / 16.).ceil() as u32;
    let top = (board.y - tile.h / 2.).ceil() as u32 + flank;
    let bottom = (board.y.floor() as u32).checked_sub(flank)?;
    let left = (board.x + tile.w / 8.).ceil() as u32;
    let right = (board.x + 2. * tile.w - tile.w / 8.).floor() as u32;
    let mut best = None;
    let brightness = |p: Color| p.map(u16::from).iter().sum::<u16>();
    for y in top..bottom {
        let pixel = |x, y| {
            let [r, g, b, _] = frame.get_pixel(x, y).0;
            [r, g, b]
        };
        let tone = pixel((left + right) / 2, y);
        if !light(tone) {
            continue;
        }
        let backed = |x| {
            dynamic::same_shade(tone, pixel(x, y))
                && [y - flank, y + flank].into_iter().all(|v| {
                    let p = pixel(x, v);
                    (0..3).all(|c| p[c] > tone[c]) && dynamic::distance(p, tone) > PAPER_EDGE
                })
        };
        let n = (left..right).filter(|&x| backed(x)).count() as u32;
        if n * 4 >= (right - left) * 3 && best.is_none_or(|old| brightness(tone) < brightness(old))
        {
            best = Some(tone);
        }
    }
    best
}

fn paper_mode(patch: &Patch, rule: Color) -> Option<Color> {
    let mut modes = HashMap::new();
    for row in patch
        .rgb
        .chunks_exact(PATCH_SIZE)
        .skip(1)
        .take(PATCH_SIZE - 2)
    {
        for &p in &row[1..PATCH_SIZE - 1] {
            if !light(p) {
                return None;
            }
            if dynamic::same_shade(p, rule) {
                *modes.entry(p).or_insert(0usize) += 1;
            }
        }
    }
    // At least one quadrant's worth of identical samples, not just
    // arbitrary close colors in a light illustration.
    let (&base, &n) = modes.iter().max_by_key(|(_, n)| **n)?;
    (n * 4 >= (PATCH_SIZE - 2).pow(2) && modes.values().filter(|&&v| v == n).count() == 1)
        .then_some(base)
}

// A single straight pixel-wide line is not a measured item contour. It
// can disappear in the normalized patch or become a false template match.
// Demand exactly constant ink and contrast on BOTH light flanks, over a
// continuous half-tile, not scattered grain or a tapering blade.
pub(super) fn isolated_stroke(frame: &RgbaImage, tile: Rect) -> bool {
    let xs = interior(tile.x, tile.w);
    let ys = interior(tile.y, tile.h);
    let stroke = |a: Color, p: Color, b: Color| {
        light(a)
            && light(b)
            && dynamic::same_shade(a, b)
            && dynamic::distance(a, p) > dynamic::FLOOR_STEP
            && dynamic::distance(b, p) > dynamic::FLOOR_STEP
    };
    let pixel = |x, y| {
        let [r, g, b, _] = frame.get_pixel(x, y).0;
        [r, g, b]
    };
    for vertical in [false, true] {
        let (across, along) = if vertical { (&xs, &ys) } else { (&ys, &xs) };
        let read = |u, v| if vertical { pixel(u, v) } else { pixel(v, u) };
        for u in across.start + 1..across.end.saturating_sub(1) {
            // Every half-length run crosses at least one of the two
            // middle pixels. Do not scan a whole native row otherwise.
            let mid = (along.start + along.end) / 2;
            let marked = |v| stroke(read(u - 1, v), read(u, v), read(u + 1, v));
            if !marked(mid) && !marked(mid - 1) {
                continue;
            }
            let mut previous = None;
            let mut run = 0;
            for v in along.clone() {
                let p = read(u, v);
                if previous != Some(p) {
                    run = 0;
                    previous = Some(p);
                }
                if marked(v) {
                    run += 1;
                    if run * 2 >= along.len() {
                        return true;
                    }
                } else {
                    run = 0;
                }
            }
        }
    }
    false
}

// A line on the panel is evidence for a paper color, not evidence that
// any particular tile is empty. Require scattered grain and continuous,
// nearly achromatic shading at source resolution.
fn bare_paper(frame: &RgbaImage, tile: Rect, base: Color) -> bool {
    // The separator occupies one normalized sample. Round outwards so a
    // fractional raster doesn't include a row of the separator itself.
    let inset = |start: f64, size: f64| {
        let pad = (size / PATCH_SIZE as f64).ceil().max(2.);
        (start.ceil() + pad) as u32..((start + size).floor() - pad) as u32
    };
    let mut xs = inset(tile.x, tile.w);
    let mut ys = inset(tile.y, tile.h);
    let pixel = |x, y| {
        let [r, g, b, _] = frame.get_pixel(x, y).0;
        [r, g, b]
    };
    // Segment fits can disagree by one source pixel. Only trim a remaining
    // antialiased seam when the ENTIRE flank is darker than its backing
    // and continues the darker grid line outside. Never trim a local mark.
    let seam = |outer: Color, edge: Color, inner: Color| {
        !light(edge) && light(inner) && (0..3).all(|c| outer[c] < edge[c] && edge[c] < inner[c])
    };
    if xs.len() < 3 || ys.len() < 3 {
        return false;
    }
    for (x, outside, inside) in [
        (xs.start, xs.start - 1, xs.start + 1),
        (xs.end - 1, xs.end, xs.end - 2),
    ] {
        if ys
            .clone()
            .all(|y| seam(pixel(outside, y), pixel(x, y), pixel(inside, y)))
        {
            if x == xs.start {
                xs.start += 1;
            } else {
                xs.end -= 1;
            }
        }
    }
    for (y, outside, inside) in [
        (ys.start, ys.start - 1, ys.start + 1),
        (ys.end - 1, ys.end, ys.end - 2),
    ] {
        if xs
            .clone()
            .all(|x| seam(pixel(x, outside), pixel(x, y), pixel(x, inside)))
        {
            if y == ys.start {
                ys.start += 1;
            } else {
                ys.end -= 1;
            }
        }
    }
    let mut paper = [0; 4];
    let mut grain = [0u16; 4];
    for y in ys.clone() {
        for x in xs.clone() {
            let p = pixel(x, y);
            let q = usize::from(x >= (xs.start + xs.end) / 2)
                + 2 * usize::from(y >= (ys.start + ys.end) / 2);
            if p == base {
                paper[q] += 1;
            } else {
                let delta: [f64; 3] = std::array::from_fn(|c| f64::from(p[c]) - f64::from(base[c]));
                let shift = delta.iter().sum::<f64>() / 3.;
                // Shadow shifts all channels together. Allow one floor step
                // of quantization plus proportional variation in the tint.
                if !light(p)
                    || shift.abs() > 2. * PAPER_EDGE
                    || delta
                        .iter()
                        .any(|v| (v - shift).abs() > dynamic::FLOOR_STEP + shift.abs() / 5.)
                {
                    return false;
                }
                if dynamic::same_shade(p, base) {
                    if shift > 0. {
                        // Three channel differences of at most one floor
                        // step give a positive sum in 1..=12.
                        grain[q] |= 1 << delta.iter().sum::<f64>() as u32;
                    } else if delta.iter().all(|v| v.abs() <= dynamic::FLOOR_STEP / 2.) {
                        paper[q] += 1;
                    }
                }
            }
            if (x > xs.start && dynamic::distance(p, pixel(x - 1, y)) > PAPER_EDGE)
                || (y > ys.start && dynamic::distance(p, pixel(x, y - 1)) > PAPER_EDGE)
            {
                return false;
            }
        }
    }
    // Broad shading can cover a whole corner. Require near-base pixels
    // plus multiple different highlights, not a wash or a two-tone stripe.
    (0..4).all(|q| paper[q] >= 3 && grain[q].count_ones() >= 2)
}

pub(super) fn classify(
    frame: &RgbaImage,
    board: Rect,
    patches: &[Patch],
    completed: &[CompletedObject],
    cards: &[Option<CardTemplate>; 3],
    rule: Option<Color>,
    cells: &mut [String],
) {
    if completed.iter().enumerate().any(|(i, a)| {
        completed[..i].iter().any(|b| {
            a.x < b.x + b.width
                && b.x < a.x + a.width
                && a.y < b.y + b.height
                && b.y < a.y + a.height
        })
    }) {
        return;
    }
    let paper = shared_paper(patches, completed, rule);
    // Do not lose a previously visible shade when another object finishes:
    // the margins of the two objects may not include the board-edge shadow.
    // The panel route must still agree with any completed paper witnesses.
    if let Some(rule) = rule.filter(|_| {
        if completed.is_empty() {
            cards.iter().all(Option::is_some)
        } else {
            paper.is_some()
        }
    }) {
        let mut ink = HashMap::new();
        for (i, cell) in cells.iter_mut().enumerate() {
            if cell != "uncertain" {
                continue;
            }
            let Some(base) = paper_mode(&patches[i], rule) else {
                continue;
            };
            if paper.is_some_and(|p| p != base) {
                continue;
            }
            let card_ink = ink.entry(base).or_insert_with(|| {
                cards
                    .iter()
                    .flatten()
                    .any(|card| dynamic::card_plateau(card, base))
            });
            if !*card_ink && bare_paper(frame, board.cell(i), base) {
                *cell = "empty".into();
            }
        }
    }
    if completed.len() < 2 {
        return;
    }
    let mut references = Vec::new();
    for (i, cell) in cells.iter_mut().enumerate() {
        if cell != "uncertain" || !plausible(&patches[i], paper) {
            continue;
        }
        let mut colors = HashSet::new();
        if !shades(frame, board.cell(i), true, &mut colors) {
            continue;
        }
        if references.is_empty() {
            for object in completed {
                let mut palette = HashSet::new();
                for y in object.y..object.y + object.height {
                    for x in object.x..object.x + object.width {
                        shades(frame, board.cell(y * COLS + x), false, &mut palette);
                    }
                }
                references.push(palette.into_iter().collect::<Vec<_>>());
            }
        }
        // A complete set of witnesses on each of two objects, not a union
        // of unrelated colors. Require one floor step on every RGB channel.
        let supports = |palette: &[Color]| {
            colors.iter().all(|p| {
                palette
                    .iter()
                    .any(|q| (0..3).all(|k| p[k].abs_diff(q[k]) <= 4))
            })
        };
        if references
            .iter()
            .filter(|palette| supports(palette))
            .nth(1)
            .is_some()
        {
            *cell = "empty".into();
        }
    }
}
