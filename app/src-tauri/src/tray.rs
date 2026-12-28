//! Recover the tray's absolute origin from its three enclosed shape wells.
//! Measure local scale from the spacing of the three marks before cropping.
//! No inventory digit or item class participates in the search.
use super::{badges, card_rect, coords, Rect, RgbaImage};

const NOISE: i32 = 3;

fn luma(frame: &RgbaImage, x: i32, y: i32) -> i32 {
    let p = frame.get_pixel(x as u32, y as u32);
    (77 * p[0] as i32 + 150 * p[1] as i32 + 29 * p[2] as i32) >> 8
}

// A row of displaced numbers (or a similarly spaced decoration) cannot
// drag the artwork with it. Check the two gutters and the top of the cards
// using independent transects, away from the badges and the item pixels.
pub(super) fn art_support(frame: &RgbaImage, r: Rect) -> bool {
    if card_rect(frame, coords(r)).is_none() {
        return false;
    }
    let s = r.w / 1920.;
    let seam = |vertical: bool, pos: f64, start: f64, span: f64| {
        let (p, q) = if vertical { (r.x, r.y) } else { (r.y, r.x) };
        let at = (p + pos * s).round() as i32;
        // Card themes vary by a narrow border, up to three design pixels.
        let radius = (3. * s).ceil() as i32;
        (at - radius..=at + radius).any(|z| {
            (0..20)
                .filter(|i| {
                    let t = (q + (start + span * (*i as f64 + 0.5) / 20.) * s) as u32;
                    let (a, b) = if vertical {
                        (
                            frame.get_pixel((z - 1) as u32, t),
                            frame.get_pixel(z as u32, t),
                        )
                    } else {
                        (
                            frame.get_pixel(t, (z - 1) as u32),
                            frame.get_pixel(t, z as u32),
                        )
                    };
                    (0..3).map(|k| a[k].abs_diff(b[k]) as i32).sum::<i32>() > 3 * 4 * NOISE
                })
                .count()
                >= 12
        })
    };
    [[357., 367.], [564., 574.]]
        .into_iter()
        .all(|pair| pair.into_iter().any(|x| seam(true, x, 889., 104.)))
        && [182., 389., 595.]
            .into_iter()
            .filter(|&x| seam(false, 873., x, 154.))
            .count()
            >= 2
}

// Shape wells have 42x32 logical crops at x = 166, 373, 579. The first
// and third crop centres are 413 design pixels apart. A repeated top edge is
// a proposal only: the enclosed masks and the art must agree independently.
// The crop positions are rounded independently. On native 1280, 1920
// and 3840-wide frames the outer light edges span ~412.25–412.5 design
// pixels between centres. Use the measured pitch, not the rounded crops.
const WELL_SPAN: f64 = 412.5;

struct Row {
    first: f64,
    last: f64,
    top: f64,
    lines: u32,
}

fn proposals(img: &RgbaImage, nominal: Rect) -> Vec<Row> {
    let s = nominal.w / 1920.;
    let flank = (2.5 * s).round().max(1.) as i32;
    // Half an item spacing on either side of the nominal shape strip.
    // Include the left and bottom anchors when the full game is wider/taller.
    let y0 = (nominal.y + (1008. - 103.) * s).floor().max(flank as f64) as i32;
    let y1 = img.height() as i32 - (32. * s).floor().max(flank as f64) as i32;
    let x1 = (nominal.x + (621. + 103.) * s)
        .ceil()
        .min(img.width() as f64) as i32;
    let mut rows = Vec::<Row>::new();
    let mut wells = Vec::new();
    for y in y0..y1 {
        wells.clear();
        let mut start = 0;
        for x in 0..x1 {
            if luma(img, x, y + flank) - luma(img, x, y - flank) > 4 * NOISE {
                continue;
            }
            let width = (x - start) as f64;
            // Use the same 3/4 .. 5/4 local pitch search as the grid.
            // Rounded corners leave less than the full 42-pixel top edge.
            if width >= 0.75 * 30. * s && width <= 1.25 * 42. * s {
                wells.push(((start + x) as f64 / 2., width));
            }
            start = x + 1;
        }
        for (i, &(left, win)) in wells.iter().enumerate() {
            for (j, &(right, end)) in wells.iter().enumerate().skip(i + 2) {
                let scale = (right - left) / WELL_SPAN;
                if scale > 1.25 * s {
                    break;
                }
                if scale < 0.75 * s || (win - end).abs() > 6. * scale {
                    continue;
                }
                if !wells[i + 1..j].iter().any(|&(mid, width)| {
                    (left + 207. * scale - mid).abs() <= 2. * scale
                        && (width - win).abs() <= 6. * scale
                }) {
                    continue;
                }
                // Merge scanlines of the same edge. Spatially distinct
                // triplets remain competitors even if the first is legible.
                let same = rows.iter_mut().find(|r| {
                    let n = r.lines as f64;
                    (r.first / n - left).abs() <= 6. * scale
                        && (r.last / n - right).abs() <= 6. * scale
                        && (r.top / n - y as f64).abs() <= 6. * scale
                });
                if let Some(r) = same {
                    r.first += left;
                    r.last += right;
                    r.top += y as f64;
                    r.lines += 1;
                } else {
                    rows.push(Row {
                        first: left,
                        last: right,
                        top: y as f64,
                        lines: 1,
                    });
                }
            }
        }
    }
    rows
}

fn refine(img: &RgbaImage, hint: Rect, row: &Row) -> Option<Rect> {
    let n = row.lines as f64;
    let step = (row.last - row.first) / n;
    let shared_scale = hint.w / 1920.;
    // Resist one-pixel changes in the measured ends of the strip. When
    // the measured spacing disagrees, derive its OWN scale from the image.
    let same = (step - WELL_SPAN * shared_scale).abs() <= 2. * shared_scale.max(1.);
    let s = if same { shared_scale } else { step / WELL_SPAN };
    let origin = |prior: f64, at: f64| {
        if same {
            prior + (at - prior).round()
        } else {
            at
        }
    };
    let x = origin(hint.x, (row.first + row.last) / (2. * n) - 393.5 * s);
    let y = origin(hint.y, row.top / n - 1009. * s);
    let mut best = f64::INFINITY;
    let mut pose = None;
    let mut agreement = None;
    // Refine the common raster phase, never one offset per fragment.
    let span = (3. * s).ceil().max(2.) as i32;
    for dy in -span..=span {
        for dx in -span..=span {
            let r = Rect {
                x: x + dx as f64,
                y: y + dy as f64,
                w: s * 1920.,
                h: s * 1080.,
            };
            if card_rect(img, coords(r)).is_none() {
                continue;
            }
            let (shapes, count, score) = badges::measure_at(img, r);
            if count != 3 || shapes.iter().any(|d| d.contains(&0)) {
                continue;
            }
            if agreement.as_ref().is_some_and(|v| *v != shapes) {
                return None;
            }
            agreement = Some(shapes);
            if score < best {
                best = score;
                pose = Some(r);
            }
        }
    }
    let mut r = pose?;
    if !same {
        // A subpixel change to either measured end can move an extrapolated
        // origin. Resolve a tie with a physical left/bottom anchor only
        // when the same complete masks and artwork support it.
        let edge = Rect {
            x: 0.,
            y: img.height() as f64 - r.h,
            ..r
        };
        if r.x.abs() <= s
            && (r.y - edge.y).abs() <= s
            && card_rect(img, coords(edge)).is_some()
            && art_support(img, edge)
        {
            let (shapes, _, error) = badges::measure_at(img, edge);
            if error.is_finite() && agreement.as_ref() == Some(&shapes) {
                r = edge;
            }
        }
    }
    art_support(img, r).then_some(r)
}

pub(super) fn search(img: &RgbaImage, hint: Rect) -> Option<Rect> {
    let mut found = None;
    for row in proposals(img, hint).iter().filter(|r| r.lines >= 2) {
        if let Some(candidate) = refine(img, hint, row) {
            if found.is_some() {
                return None;
            }
            found = Some(candidate);
        }
    }
    found
}
