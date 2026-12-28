//! Compare a narrow fragment against cross-sections of an actual completed
//! object on this board. Completion darkens the art but preserves its outline.
use super::super::{
    dynamic::{distance, MATCH_CELL},
    experiment, selection_green, Rect,
};
use super::{constraints::Geometry, is_observation, Analysis, Config, COLS, ROWS};
use image::RgbaImage;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, PartialEq)]
pub(super) struct Evidence {
    pub aligned: BTreeMap<usize, Geometry>,
    // Only measured alternatives, never unobserved parts of the template.
    pub incompatible: BTreeSet<(usize, Geometry)>,
    pub undirected: BTreeSet<(usize, usize)>,
    // A second, independently oriented fragment of the same section. Keep
    // this dependency in the memo key; never learn these as new references.
    pub paired: BTreeMap<usize, usize>,
}
const LINES: usize = 11;

type Section = [(f64, f64); 2]; // (width, center) at two antialias coverage levels
struct Profile {
    lines: [Section; LINES],
    pitch: f64,
    narrowing: Option<bool>,
    // Overlapping edge ranges cannot establish direction alone. They can
    // still veto a proposed rotation if the two flanks do not change together.
    trend: Option<bool>,
}

fn median(values: &mut [f64]) -> f64 {
    let mid = values.len() / 2;
    *values.select_nth_unstable_by(mid, f64::total_cmp).1
}

fn profile(
    frame: &RgbaImage,
    tile: super::super::Rect,
    vertical: bool,
    contrast: f64,
) -> Option<Profile> {
    section_profile(frame, tile, vertical, contrast).filter(|p| p.narrowing.is_some())
}

fn section_profile(
    frame: &RgbaImage,
    tile: super::super::Rect,
    vertical: bool,
    contrast: f64,
) -> Option<Profile> {
    let (across, pitch, along, length) = if vertical {
        (tile.x, tile.w, tile.y, tile.h)
    } else {
        (tile.y, tile.h, tile.x, tile.w)
    };
    let start = (across + 0.08 * pitch).round() as u32;
    let end = (across + 0.92 * pitch).round() as u32;
    let margin = (end - start) as usize / 8;
    if margin < 2 {
        return None;
    }
    let mut lines = [[(0., 0.); 2]; LINES];
    // Separate native scanline bands; each median needs at least three rows.
    // A single resampled row must never masquerade as multiple measurements.
    let band_edge = |i| (along + length * (0.04 + 0.92 * i as f64 / LINES as f64)).round() as u32;
    for (i, line) in lines.iter_mut().enumerate() {
        let (v0, v1) = (band_edge(i), band_edge(i + 1));
        if v1 - v0 < 3 {
            return None;
        }
        let mut rows = Vec::new();
        for v in v0..v1 {
            let pixel = |u| {
                if vertical {
                    frame.get_pixel(u, v).0
                } else {
                    frame.get_pixel(v, u).0
                }
            };
            let mut margins: Vec<_> = (start..start + margin as u32)
                .chain(end - margin as u32..end)
                .map(pixel)
                .collect();
            let bg: [u8; 3] =
                std::array::from_fn(|c| margins.select_nth_unstable_by_key(margin, |p| p[c]).1[c]);
            let d: Vec<_> = (start..end)
                .map(|u| {
                    let p = pixel(u);
                    (0..3).map(|c| bg[c].abs_diff(p[c]) as f64).sum::<f64>() / 3.
                })
                .collect();
            // Full contrast is still required for actual foreground. Measure
            // the flanks at half and three-quarter contrast: at a fractional
            // raster edge a pixel mixes the ink and its local background.
            if !d.iter().any(|&v| v > contrast) {
                continue;
            }
            let section = |level| {
                let left = d.iter().position(|&v| v > level)?;
                let right = d.iter().rposition(|&v| v > level)?;
                if left <= margin || right >= d.len() - margin || left == right {
                    return None;
                }
                let edge = |out: usize, inside: usize| {
                    out as f64
                        + (inside as f64 - out as f64) * (level - d[out]) / (d[inside] - d[out])
                };
                let l = edge(left - 1, left);
                let r = edge(right + 1, right);
                if r - l >= pitch * 0.5 {
                    return None;
                }
                Some((
                    (r - l) / pitch,
                    (start as f64 + (r + l) * 0.5 - across) / pitch - 0.5,
                ))
            };
            if let (Some(low), Some(high)) = (section(contrast * 0.5), section(contrast * 0.75)) {
                rows.push([low, high]);
            }
        }
        if rows.len() < 3 || rows.len() * 2 <= (v1 - v0) as usize {
            return None;
        }
        for level in 0..2 {
            line[level] = (
                median(&mut rows.iter().map(|r| r[level].0).collect::<Vec<_>>()),
                median(&mut rows.iter().map(|r| r[level].1).collect::<Vec<_>>()),
            );
        }
    }
    // Direction must be measured rather than inferred from a small RMS gap.
    // Early, middle and late widths must be strictly ordered even across
    // contrast levels, with more than one native pixel of end-to-end change.
    let interval = |start: usize| {
        let [wide, narrow] = std::array::from_fn(|k| {
            median(
                &mut lines[start..start + 3]
                    .iter()
                    .map(|s| s[k].0)
                    .collect::<Vec<_>>(),
            )
        });
        (narrow, wide)
    };
    let (a, b, c) = (interval(0), interval((LINES - 3) / 2), interval(LINES - 3));
    let falls = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| {
        a.0 > b.1 && b.0 > c.1 && (a.0 - c.1) * pitch > 1.
    };
    let narrowing = if falls(a, b, c) {
        Some(true)
    } else if falls(c, b, a) {
        Some(false)
    } else {
        None
    };
    let trends = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| {
        a.0 > b.0 && b.0 > c.0 && a.1 > b.1 && b.1 > c.1 && ((a.0 - c.0) + (a.1 - c.1)) * pitch > 2.
    };
    let trend = if trends(a, b, c) {
        Some(true)
    } else if trends(c, b, a) {
        Some(false)
    } else {
        None
    };
    Some(Profile {
        lines,
        pitch,
        narrowing,
        trend,
    })
}

// Compare widths and centerlines at both contrast levels; keep the worse
// error. A half-turn reverses the sampled order and the transverse offsets.
fn error(observed: &Profile, reference: &Profile, reversed: bool, swapped: bool) -> (f64, f64) {
    let (mut widths, mut centers) = (0.0f64, 0.0f64);
    for level in 0..2 {
        let (mut width, mut center) = (0., 0.);
        for (i, line) in observed.lines.iter().enumerate() {
            let (w, c) = line[level];
            let (rw, rc) = reference.lines[if reversed { LINES - 1 - i } else { i }][level];
            width += (w - rw).powi(2);
            center += (c - if reversed ^ swapped { -rc } else { rc }).powi(2);
        }
        widths = widths.max(width);
        centers = centers.max(center);
    }
    let pixels = |s: f64| (s / LINES as f64).sqrt() * observed.pitch.min(reference.pitch);
    (pixels(widths), pixels(centers))
}

// Read a square of native pixels in long-axis order. A 90-degree turn must
// reverse the transverse axis, not transpose it (highlights are asymmetric).
// Count real contrast against the floor on each scanline, including bright
// reflections that cannot pass a generic dark/chromatic ink filter.
struct Strip {
    pixels: Vec<([u8; 3], bool)>,
    width: usize,
}

impl Strip {
    fn read(
        frame: &RgbaImage,
        cell: Rect,
        vertical: bool,
        cfg: &experiment::Config,
    ) -> Option<Self> {
        let side = cell.w.min(cell.h).round() as usize;
        if side < MATCH_CELL {
            return None;
        }
        let border = (side * cfg.reliable_border + MATCH_CELL / 2) / MATCH_CELL;
        let inner = border..side - border;
        let margin = inner.len() / 8;
        if margin == 0 {
            return None;
        }
        let mut pixels = Vec::with_capacity(inner.len().pow(2));
        let mut ink = Vec::new();
        let mut ends = Vec::with_capacity(2 * margin);
        let (x, y) = (cell.x.round() as u32, cell.y.round() as u32);
        if x + side as u32 > frame.width() || y + side as u32 > frame.height() {
            return None;
        }
        for v in inner.clone() {
            let pixel = |u| {
                let (i, j) = if vertical { (u, v) } else { (v, side - 1 - u) };
                let [r, g, b, _] = frame.get_pixel(x + i as u32, y + j as u32).0;
                [r, g, b]
            };
            ends.clear();
            ends.extend(
                inner
                    .clone()
                    .take(margin)
                    .chain(inner.clone().rev().take(margin))
                    .map(pixel),
            );
            let bg =
                std::array::from_fn(|k| ends.select_nth_unstable_by_key(margin, |p| p[k]).1[k]);
            for u in inner.clone() {
                let p = pixel(u);
                let visible = distance(p, bg) > cfg.mismatch_error;
                if visible {
                    if selection_green(p) {
                        return None;
                    }
                    ink.push(p.into_iter().map(f64::from).sum::<f64>() / 3.);
                }
                pixels.push((p, visible));
            }
        }
        // Compare physical areas, not raw pixel totals from different resolutions.
        let area = ink.len() as f64 * (MATCH_CELL as f64 / side as f64).powi(2);
        let (std, varied) = experiment::texture(&mut ink);
        (area >= cfg.min_anchor_pixels as f64 && std >= cfg.min_texture_std && varied).then_some(
            Self {
                pixels,
                width: inner.len(),
            },
        )
    }

    fn matches(&self, peer: &Self, reverse: bool, cfg: &Config) -> bool {
        // Compare the union of foreground in both directions, never the
        // abundant matching floor. Each third must support the same rotation.
        let w = self.width;
        if peer.width != w {
            return false;
        }
        // Each sprite and its measured tile origin are independently rounded
        // (four half-pixel errors). Register one shift for the whole strip.
        const PHASE: usize = 2;
        let errors = |flip: bool, shift: usize| -> [f64; 3] {
            std::array::from_fn(|part| {
                let (mut sum, mut count) = (0., 0usize);
                for row in part * w / 3..(part + 1) * w / 3 {
                    for i in row * w + PHASE..(row + 1) * w - PHASE {
                        let j = i + shift - PHASE;
                        let (p, ink) = self.pixels[i];
                        let (q, other) = peer.pixels[if flip { w * w - 1 - j } else { j }];
                        if ink || other {
                            sum += distance(p, q);
                            count += 1;
                        }
                    }
                }
                if count == 0 {
                    f64::INFINITY
                } else {
                    sum / count as f64
                }
            })
        };
        let opposite: [_; 2 * PHASE + 1] = std::array::from_fn(|shift| errors(!reverse, shift));
        (0..=2 * PHASE).any(|shift| {
            errors(reverse, shift)
                .iter()
                .enumerate()
                .all(|(part, &direct)| {
                    direct <= cfg.matching.extraction.color_error_max
                        && opposite.iter().all(|e| {
                            e[part].is_finite()
                                && e[part]
                                    > direct + cfg.scoring.geometry_competition.error_tolerance
                        })
                })
        })
    }
}

fn corroborate(
    frame: &RgbaImage,
    board: Rect,
    sections: &BTreeMap<usize, BTreeSet<Geometry>>,
    cfg: &Config,
    evidence: &mut Evidence,
) {
    // Only direct, unique completed-object matches may act as witnesses.
    // No chains of inferred matches and no references from previous frames.
    let mut strips = BTreeMap::new();
    let mut pairs = Vec::new();
    for (&anchor, options) in sections {
        let mut supported = BTreeMap::new();
        for &g in options {
            if evidence
                .aligned
                .get(&anchor)
                .is_some_and(|&known| known != g)
            {
                continue;
            }
            for (&peer, &source) in &evidence.aligned {
                if peer == anchor || source.item_index != g.item_index || g == source {
                    continue;
                }
                let offset =
                    |i: usize, r: Geometry| (i % COLS) as u32 - r.x + ((i / COLS) as u32 - r.y);
                let (a, b) = (offset(anchor, g), offset(peer, source));
                for reverse in [false, true] {
                    if a != (if reverse { g.w.max(g.h) - 1 - b } else { b }) {
                        continue;
                    }
                    let keys = [(anchor, g.h > 1), (peer, source.h > 1)];
                    for (i, vertical) in keys {
                        strips.entry((i, vertical)).or_insert_with(|| {
                            Strip::read(frame, board.cell(i), vertical, &cfg.matching)
                        });
                    }
                    if let [Some(target), Some(other)] = keys.map(|k| strips[&k].as_ref()) {
                        if target.matches(other, reverse, cfg) {
                            supported.insert(g, peer);
                        }
                    }
                }
            }
        }
        if supported.len() == 1 {
            let (g, peer) = supported.pop_first().unwrap();
            pairs.push((anchor, g, peer));
        }
    }
    for (anchor, g, peer) in pairs {
        // Transfer only the measured reciprocal contradiction. The reference
        // already ruled out its opposite section, and all three bands here
        // distinguished the rotation from a half-turn.
        if evidence
            .incompatible
            .iter()
            .any(|&(i, other)| i == peer && other.item_index == g.item_index)
        {
            if let Some(other) = reciprocal(anchor, g) {
                evidence.incompatible.insert((anchor, other));
            }
        }
        evidence.paired.insert(anchor, peer);
        evidence.aligned.insert(anchor, g);
        evidence.undirected.remove(&(anchor, g.item_index));
    }
}

fn reciprocal(anchor: usize, g: Geometry) -> Option<Geometry> {
    let x = (2 * (anchor % COLS) as u32).checked_sub(g.x + g.w - 1)?;
    let y = (2 * (anchor / COLS) as u32).checked_sub(g.y + g.h - 1)?;
    let other = Geometry { x, y, ..g };
    (other != g && x + g.w <= COLS as u32 && y + g.h <= ROWS as u32).then_some(other)
}

pub(super) fn measure(frame: &RgbaImage, a: &Analysis, cfg: &Config) -> Evidence {
    let contrast = cfg.matching.mismatch_error;
    let mut evidence = Evidence::default();
    if !a.cells.iter().any(|s| is_observation(s)) {
        return evidence;
    }
    let Some([x, y, w, h]) = a.board else {
        return evidence;
    };
    let board = super::super::Rect {
        x: x * frame.width() as f64,
        y: y * frame.height() as f64,
        w: w * frame.width() as f64,
        h: h * frame.height() as f64,
    };
    let mut references = Vec::new();
    for obj in &a.completed_objects {
        let length = obj.width.max(obj.height);
        if obj.width.min(obj.height) != 1
            || length <= 1
            || obj.x + obj.width > COLS
            || obj.y + obj.height > ROWS
        {
            continue;
        }
        let fits = |s: &[u32; 2]| s[0].min(s[1]) == 1 && s[0].max(s[1]) == length as u32;
        let item = if let Some(item) = obj.item_index {
            if !a.shapes.get(item).is_some_and(fits) {
                continue;
            }
            item
        } else {
            if a.shapes.len() != 3 || a.shapes.iter().any(|s| s.contains(&0)) {
                continue;
            }
            let mut matches = a.shapes.iter().enumerate().filter(|(_, s)| fits(s));
            let Some((item, _)) = matches.next() else {
                continue;
            };
            if matches.next().is_some() {
                continue;
            }
            item
        };
        let vertical = obj.height > 1;
        let cells =
            (0..length).map(|i| (obj.y * COLS + obj.x) + i * if vertical { COLS } else { 1 });
        if !cells.clone().all(|j| a.cells[j] == "completed") {
            continue;
        }
        for (offset, cell) in cells.enumerate() {
            if let Some(p) = profile(frame, board.cell(cell), vertical, contrast) {
                references.push((item, length, vertical, offset, p));
            }
        }
    }
    if references.is_empty() {
        return evidence;
    }
    let mut sections = BTreeMap::new();
    for (anchor, _) in a
        .cells
        .iter()
        .enumerate()
        .filter(|(_, s)| is_observation(s))
    {
        let (ax, ay) = (anchor % COLS, anchor / COLS);
        let mut scores = BTreeMap::<Geometry, f64>::new();
        for vertical in [true, false] {
            let Some(obs) = section_profile(frame, board.cell(anchor), vertical, contrast) else {
                continue;
            };
            for &(item, length, ref_vertical, offset, ref reference) in &references {
                for reversed in [false, true] {
                    if obs.narrowing.is_some()
                        && obs.narrowing != reference.narrowing.map(|n| n ^ reversed)
                    {
                        continue;
                    }
                    let offset = if reversed {
                        length - 1 - offset
                    } else {
                        offset
                    };
                    let (w, h) = if vertical { (1, length) } else { (length, 1) };
                    let Some(x) = ax.checked_sub(if vertical { 0 } else { offset }) else {
                        continue;
                    };
                    let Some(y) = ay.checked_sub(if vertical { offset } else { 0 }) else {
                        continue;
                    };
                    if x + w > COLS || y + h > ROWS {
                        continue;
                    }
                    let g = Geometry {
                        item_index: item,
                        x: x as u32,
                        y: y as u32,
                        w: w as u32,
                        h: h as u32,
                    };
                    let (width, center) =
                        error(&obs, reference, reversed, vertical != ref_vertical);
                    let e = width.max(center);
                    if width <= 1. && obs.trend == reference.narrowing.map(|n| n ^ reversed) {
                        sections
                            .entry(anchor)
                            .or_insert_with(BTreeSet::new)
                            .insert(g);
                    }
                    if obs.narrowing.is_none() {
                        // Even if subpixel centering prevents a positive match,
                        // an undirected width match must veto a color-only guess.
                        if width <= 1. {
                            evidence.undirected.insert((anchor, item));
                        }
                        continue;
                    }
                    scores.entry(g).and_modify(|s| *s = s.min(e)).or_insert(e);
                }
            }
        }
        // Require agreement within one native pixel and a full two-pixel
        // separation from any other footprint, with a compatible measured taper.
        let mut by_error: Vec<_> = scores.into_iter().collect();
        by_error.sort_by(|a, b| a.1.total_cmp(&b.1));
        if let Some(&(g, best)) = by_error.first() {
            if best <= 1. && by_error.get(1).is_none_or(|(_, next)| next - best > 2.) {
                evidence.aligned.insert(anchor, g);
                // Reciprocal offsets use the two sections on opposite sides
                // of the same object's midpoint. We measured both tapers:
                // one agrees within a pixel, the other misses by >2 more.
                // This is negative geometry evidence, not a new RGB score.
                if let Some(other) = reciprocal(anchor, g) {
                    if by_error[1..]
                        .iter()
                        .any(|&(candidate, _)| candidate == other)
                    {
                        evidence.incompatible.insert((anchor, other));
                    }
                }
            }
        }
    }
    if sections.len() > 1 && !evidence.aligned.is_empty() {
        corroborate(frame, board, &sections, cfg, &mut evidence);
    }
    evidence
}

#[cfg(test)]
mod tests {
    use super::super::super::CompletedObject;
    use super::super::config;
    use super::*;
    use image::Rgba;

    // A horizontal, off-center tapered strip with its middle section revealed
    // elsewhere, rotated a quarter turn. The counterpart has different ink.
    fn board() -> (RgbaImage, Analysis) {
        const CELL: usize = 64;
        let mut frame = RgbaImage::from_pixel(
            (COLS * CELL) as u32,
            (ROWS * CELL) as u32,
            Rgba([180, 195, 210, 255]),
        );
        let anchor = COLS * 2 + 6;
        let mut cells = vec!["unknown".into(); COLS * ROWS];
        cells[..3].fill("completed".into());
        cells[anchor] = "uncertain".into();
        for t in 0..3 * CELL {
            let width = 27. - t as f64 / 8.;
            for u in 0..CELL {
                if (u as f64 - 35.).abs() > width / 2. {
                    continue;
                }
                frame.put_pixel(t as u32, u as u32, Rgba([80, 86, 89, 255]));
                if t / CELL == 1 {
                    frame.put_pixel(
                        (6 * CELL + CELL - u) as u32,
                        (2 * CELL + t % CELL) as u32,
                        Rgba([26, 65, 130, 255]),
                    );
                }
            }
        }
        (
            frame,
            Analysis {
                patches: Default::default(),
                obstructed: 0,
                panel_rule: None,
                board: Some([0., 0., 1., 1.]),
                cells,
                shapes: vec![[3, 1], [4, 1], [2, 2]],
                completed_objects: vec![CompletedObject {
                    item_index: None,
                    x: 0,
                    y: 0,
                    width: 3,
                    height: 1,
                }],
                present: true,
                reference_ready: [true; 3],
                card_fingerprints: [None, None, None],
                finish: [false; 3],
                candidate_constraints: vec![],
                message: String::new(),
                fresh_initial_grid: false,
                manual_cover_mismatch: false,
            },
        )
    }
    #[test]
    fn quarter_turn_uses_the_unique_section_but_repeated_sections_are_ambiguous() {
        let (mut frame, a) = board();
        let anchor = 2 * COLS + 6;
        assert_eq!(
            measure(&frame, &a, config().unwrap()).aligned.get(&anchor),
            Some(&Geometry {
                item_index: 0,
                x: 6,
                y: 1,
                w: 1,
                h: 3
            })
        );
        let duplicated = image::imageops::crop_imm(&frame, 64, 0, 64, 64).to_image();
        image::imageops::replace(&mut frame, &duplicated, 0, 0);
        assert!(
            measure(&frame, &a, config().unwrap()) == Evidence::default(),
            "two indistinguishable starts"
        );
    }
    #[test]
    fn ambiguous_card_shape_low_resolution_and_flat_stripes_are_not_evidence() {
        let (frame, mut a) = board();
        a.shapes[2] = [1, 3];
        assert!(
            measure(&frame, &a, config().unwrap()) == Evidence::default(),
            "no attribution for an untyped silhouette shared by two cards"
        );
        a.completed_objects[0].item_index = Some(0);
        assert!(
            !measure(&frame, &a, config().unwrap()).aligned.is_empty(),
            "an independently typed completed object remains usable"
        );
        let small = image::imageops::resize(
            &frame,
            (COLS * 20) as u32,
            (ROWS * 20) as u32,
            image::imageops::FilterType::Triangle,
        );
        assert!(
            measure(&small, &a, config().unwrap()) == Evidence::default(),
            "taper below source-pixel precision"
        );
        let stripe = RgbaImage::from_fn(64, 64, |x, _| {
            if (24..40).contains(&x) {
                Rgba([20, 60, 80, 255])
            } else {
                Rgba([180, 195, 210, 255])
            }
        });
        assert!(profile(
            &stripe,
            Rect {
                x: 0.,
                y: 0.,
                w: 64.,
                h: 64.
            },
            true,
            35.
        )
        .is_none());
    }
}
