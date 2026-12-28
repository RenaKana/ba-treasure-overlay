//! Read the three bottom-anchored shape badges independently of the item art.
//! The face is the area enclosed by its light border, including the ink.
//! Counting only light pixels makes a dense, perfectly valid grid disappear.
use super::{anchored_viewport, viewport_sample, LayoutAnchor, Rect, COLS, ROWS};
use image::RgbaImage;

const W: usize = 42;
const H: usize = 32;
const N: usize = W * H;
// Icon well inside the 42x32 design crop. Follow components beyond the well
// so a cut-off square cannot masquerade as a smaller complete one.
const X: std::ops::Range<usize> = 5..37;
const Y: std::ops::Range<usize> = 3..29;

pub(super) fn read_shapes(frame: &RgbaImage, viewport: Rect) -> (Vec<[u32; 2]>, usize) {
    let (shapes, anchors, _) = aligned(frame, viewport);
    (shapes, anchors)
}

// A damaged slot is not a motion cue. Require one crop in which ALL three
// complete grids are centered, including the already readable neighbours.
pub(super) fn aligned(frame: &RgbaImage, viewport: Rect) -> (Vec<[u32; 2]>, usize, (i32, i32)) {
    let viewport = anchored_viewport(viewport, LayoutAnchor::Bottom);
    let (original, anchors, _) = read_at(frame, viewport);
    if !original.iter().any(|s| s.contains(&0)) {
        return (original, anchors, (0,0));
    }
    let mut result = None;
    let mut best = (f64::INFINITY, (0,0));
    for dy in -1..=1 {
        for dx in -1..=1 {
            if (dx,dy)==(0,0) { continue; }
            let check = Rect { x: viewport.x + dx as f64, y: viewport.y + dy as f64, ..viewport };
            let (shapes, _, error) = read_at(frame, check);
            if shapes.iter().any(|s| s.contains(&0)) { continue; }
            if original.iter().zip(&shapes).any(|(a,b)| *a != [0,0] && a != b)
                || result.as_ref().is_some_and(|seen| *seen != shapes)
            {
                return (original, anchors, (0,0));
            }
            if error < best.0 {
                best = (error, (dx,dy));
            }
            result = Some(shapes);
        }
    }
    // Each dark grid must lie within subpixel sampling uncertainty of
    // its well centre; equal shape votes alone cannot prove registration.
    if let Some(shapes) = result.filter(|_| best.0.is_finite()) {
        (shapes, 3, best.1)
    } else {
        // Artwork themes may move the entire badge strip vertically
        // inside its well. Two undamaged grids must stay unchanged and
        // all three marks must be centered in one common crop. This is
        // NOT evidence to move card artwork, inventory or the viewport.
        if original.iter().filter(|s| !s.contains(&0)).count() == 2 {
            let mut recovered = None;
            let margin = ((H - Y.len()) as f64 * viewport.w / 1920.).ceil() as i32;
            for dy in (2..=margin).flat_map(|y| [-y, y]) {
                let shifted = Rect { y: viewport.y + dy as f64, ..viewport };
                let (shapes, _, err) = read_at(frame, shifted);
                if !err.is_finite() || shapes.iter().any(|s| s.contains(&0)) {continue;}
                if original.iter().zip(&shapes).any(|(a,b)| *a != [0,0] && a != b)
                    || recovered.as_ref().is_some_and(|seen| *seen != shapes)
                {
                    return (original, anchors, (0,0));
                }
                recovered = Some(shapes);
            }
            if let Some(shapes) = recovered {return (shapes,3,(0,0));}
        }
        (original, anchors, (0,0))
    }
}

fn read_at(frame: &RgbaImage, viewport: Rect) -> (Vec<[u32; 2]>, usize, f64) {
    measure(frame, viewport, 0.75)
}

// Locate the common centre of three complete masks. This only ranks possible
// translations. A candidate still has to pass the original reader unmodified.
pub(super) fn measure_at(frame: &RgbaImage, viewport: Rect) -> (Vec<[u32; 2]>, usize, f64) {
    measure(frame, viewport, 0.75 + viewport.w/1920.)
}

fn measure(frame: &RgbaImage, viewport: Rect, tolerance:f64) -> (Vec<[u32; 2]>, usize, f64) {
    let mut error = 0.;
    let mut anchors = 0;
    let mut shapes = Vec::with_capacity(3);
    for left in [166., 373., 579.] {
        let pixels = std::array::from_fn(|i| {
            let [r, g, b] = viewport_sample(
                frame,
                viewport,
                left + (i % W) as f64,
                1008. + (i / W) as f64,
            );
            ((77 * r as u16 + 150 * g as u16 + 29 * b as u16 + 128) >> 8) as u8
        });
        let (anchored, shape, centre) = badge(&pixels);
        for (coordinate, size) in [(centre[0], W), (centre[1], H)] {
            let delta = (coordinate - (size-1) as f64 * 0.5) * viewport.w/1920.;
            // Half a raster pixel plus the quarter-sample uncertainty of
            // averaging two rounded edges. Reject rather than truncate ink.
            if delta.abs() > tolerance { error = f64::INFINITY; }
            error += delta*delta;
        }
        anchors += usize::from(anchored);
        shapes.push(shape);
    }
    (shapes, anchors, error)
}

fn neighbors(i: usize) -> impl Iterator<Item = usize> {
    let x = i % W;
    [
        (x > 0).then(|| i - 1),
        (x + 1 < W).then_some(i + 1),
        (i >= W).then(|| i - W),
        (i + W < N).then_some(i + W),
    ]
    .into_iter()
    .flatten()
}

// Follow the *outside* of the light face. Internal squares and narrow gaps
// can merge at small scales; this must not change the outer contour.
fn outside(pixels: &[u8; N], face: u16) -> [bool; N] {
    let mut exterior = [false; N];
    let mut stack = Vec::new();
    let is_light = |i: usize| pixels[i] as u16 * 5 >= face * 4;
    for i in (0..W)
        .chain(N - W..N)
        .chain((1..H - 1).flat_map(|y| [y * W, (y + 1) * W - 1]))
    {
        if !is_light(i) {
            exterior[i] = true;
            stack.push(i);
        }
    }
    while let Some(i) = stack.pop() {
        for j in neighbors(i) {
            if !exterior[j] && !is_light(j) {
                exterior[j] = true;
                stack.push(j);
            }
        }
    }
    exterior
}

fn badge(pixels: &[u8; N]) -> (bool, [u32; 2], [f64; 2]) {
    // Retain the local palette of this particular card, including Finish.
    let mut inner: Vec<_> = Y.flat_map(|y| pixels[y * W..][X].iter().copied()).collect();
    let quartile = inner.len() * 3 / 4;
    let face = *inner.select_nth_unstable(quartile).1 as u16;
    let mut seen = outside(pixels, face);
    // Leave one normalized sample for antialiasing at the edge of the well.
    // The rest must be inside a single face, not loose highlights on artwork.
    if (Y.start + 1..Y.end - 1)
        .any(|y| seen[y * W + X.start + 1..y * W + X.end - 1].contains(&true))
    {
        return (false, [0, 0], [0.;2]);
    }
    let dark = |i: usize| (pixels[i] as u16) * 20 < face * 13;
    let mut centers = Vec::new();
    let mut incomplete = false;
    let mut stack = Vec::new();
    for y in Y {
        for x in X {
            let seed = y * W + x;
            if seen[seed] || !dark(seed) {
                continue;
            }
            stack.push(seed);
            seen[seed] = true;
            let (mut left, mut right, mut top, mut bottom, mut area) = (x, x, y, y, 0);
            while let Some(i) = stack.pop() {
                left = left.min(i % W);
                right = right.max(i % W);
                top = top.min(i / W);
                bottom = bottom.max(i / W);
                area += 1;
                for j in neighbors(i) {
                    if !seen[j] && dark(j) {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
            let (w, h) = (right + 1 - left, bottom + 1 - top);
            if area >= 6
                && X.contains(&left)
                && X.contains(&right)
                && Y.contains(&top)
                && Y.contains(&bottom)
                && (3..=10).contains(&w)
                && (3..=10).contains(&h)
                && (0.6..1.6).contains(&(w as f64 / h as f64))
            {
                centers.push([(left + right) as f64 / 2., (top + bottom) as f64 / 2.]);
            } else if area >= 3 {
                incomplete = true;
            }
        }
    }
    let anchored = !centers.is_empty();
    let shape = if incomplete {
        None
    } else {
        dimensions(&centers)
    };
    let centre = if shape.is_some() {
        std::array::from_fn(|axis| centers.iter().map(|p| p[axis]).sum::<f64>() / centers.len() as f64)
    } else { [0.; 2] };
    (anchored, shape.unwrap_or([0, 0]), centre)
}

fn axis(centers: &[[f64; 2]], dim: usize) -> Option<Vec<f64>> {
    let mut values: Vec<_> = centers.iter().map(|c| c[dim]).collect();
    values.sort_by(f64::total_cmp);
    // A square is at least three samples wide. Centers on the same line
    // can drift with rasterization, but adjacent lines must stay separate.
    let mut lines = Vec::new();
    for group in values.chunk_by(|a, b| b - a <= 3.) {
        if group.last()? - group[0] > 3. {
            return None;
        }
        lines.push(group.iter().sum::<f64>() / group.len() as f64);
    }
    if lines.len() > 2 {
        let pitch = (lines.last()? - lines[0]) / (lines.len() - 1) as f64;
        if lines
            .iter()
            .enumerate()
            .any(|(i, x)| (x - lines[0] - i as f64 * pitch).abs() > 1.5)
        {
            return None;
        }
    }
    Some(lines)
}

fn dimensions(centers: &[[f64; 2]]) -> Option<[u32; 2]> {
    if centers.is_empty() || centers.len() > COLS * ROWS {
        return None;
    }
    let xs = axis(centers, 0)?;
    let ys = axis(centers, 1)?;
    let (w, h) = (xs.len(), ys.len());
    if w * h != centers.len() || !((w <= COLS && h <= ROWS) || (w <= ROWS && h <= COLS)) {
        return None;
    }
    // A missing intersection must not be cancelled by a duplicate elsewhere.
    for x in xs {
        for y in &ys {
            if centers
                .iter()
                .filter(|[a, b]| (a - x).abs() <= 1.5 && (b - y).abs() <= 1.5)
                .count()
                != 1
            {
                return None;
            }
        }
    }
    Some([w as u32, h as u32])
}
