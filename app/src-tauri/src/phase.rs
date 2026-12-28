//! A printed grid is measured from its actual separators by grid::measure.
//! A classic board has a wide bevel on each tile. Estimate the latter's
//! translation on both axes before the fine phase pass; siding or a partial
//! frame does not count as a new board.
use super::{initial, Patch, Rect, CELL_COUNT, COLS, ROWS};
use image::RgbaImage;

const RULER: &[u8; 936 + 520] = include_bytes!("bevel.edges");

pub(super) fn fit(frame: &RgbaImage, seed: Rect) -> Rect {
    let Some(dx) = shift(frame, seed, true, &RULER[..936]) else {
        return seed;
    };
    let Some(dy) = shift(frame, seed, false, &RULER[936..]) else {
        return seed;
    };
    // Leave the original subpixel and one-pixel tests in charge of small shifts.
    if dx.abs() <= 1 && dy.abs() <= 1 {
        return seed;
    }
    let board = Rect {
        x: seed.x + dx as f64,
        y: seed.y + dy as f64,
        ..seed
    };
    if board.x < 1.
        || board.y < 1.
        || board.x + board.w >= frame.width() as f64
        || board.y + board.h >= frame.height() as f64
    {
        return seed;
    }
    // Require real four-sided bevels in different rows AND columns. A
    // printed cover with a crisp single grid line has no such inset frame.
    if supported(frame, board) {
        board
    } else {
        seed
    }
}

pub(super) fn supported(frame: &RgbaImage, board: Rect) -> bool {
    let Some(references) = super::shared_references() else {
        return false;
    };
    let mut rows = 0u32;
    let mut cols = 0u32;
    for i in 0..CELL_COUNT {
        let patch = Patch::read(frame, board.cell(i));
        if initial::has_inset_frame(&patch) && references.hidden_error(&patch).is_cover() {
            rows |= 1 << (i / COLS);
            cols |= 1 << (i % COLS);
            if rows.count_ones() >= 2 && cols.count_ones() >= 3 {
                return true;
            }
        }
    }
    false
}

fn shift(frame: &RgbaImage, rect: Rect, vertical: bool, reference: &[u8]) -> Option<i32> {
    let (start, span, across, depth, count, limit) = if vertical {
        (rect.x, rect.w, rect.y, rect.h, COLS, frame.width())
    } else {
        (rect.y, rect.h, rect.x, rect.w, ROWS, frame.height())
    };
    // Beyond half a cell the neighbour is an equally plausible origin.
    let radius = (span / count as f64 / 2.).floor() as i32;
    let base = start.round() as i32 + 4;
    let end = (start + span).round() as i32 - 4;
    if base - radius < 1 || end + radius > limit as i32 || end <= base {
        return None;
    }
    let probes: [u32; 64] =
        std::array::from_fn(|i| (across + (i as f64 + 0.5) * depth / 64.) as u32);
    let mut edges: Vec<f32> = (base - radius..end + radius)
        .map(|x| {
            let mut value = 0;
            let x = x as u32;
            for &y in &probes {
                let (a, b) = if vertical {
                    (frame.get_pixel(x, y), frame.get_pixel(x - 1, y))
                } else {
                    (frame.get_pixel(y, x), frame.get_pixel(y, x - 1))
                };
                value += (0..3)
                    .map(|k| a[k].abs_diff(b[k]) as u32)
                    .sum::<u32>()
                    .min(210);
            }
            value as f32
        })
        .collect();
    let mut ruler = Vec::with_capacity((end - base) as usize);
    for x in base..end {
        let at = (x as f64 - start) * reference.len() as f64 / span;
        let j = at as usize;
        let t = at - j as f64;
        ruler.push(
            ((1. - t) * (*reference.get(j)? as f64) + t * (*reference.get(j + 1)? as f64)) as f32,
        );
    }
    // At high DPI a single physical stroke can span multiple pixels (the
    // game can upscale a lower internal raster). Integrate one design pixel
    // of the measured and reference edge projections before comparing.
    let blur = (span / reference.len() as f64 / 2.).floor() as usize;
    if blur > 0 {
        for signal in [&mut edges, &mut ruler] {
            let raw = signal.clone();
            for (i, t) in signal.iter_mut().enumerate() {
                *t = raw[i.saturating_sub(blur)..(i + blur + 1).min(raw.len())]
                    .iter()
                    .sum();
            }
        }
    }
    let mean = ruler.iter().sum::<f32>() / ruler.len() as f32;
    let mut energy = 0.;
    for a in &mut ruler {
        *a -= mean;
        energy += *a * *a;
    }
    let n = ruler.len();
    let mut total = 0f64;
    let mut sum2 = 0f64;
    for &e in &edges[..n - 1] {
        total += e as f64;
        sum2 += (e as f64).powi(2);
    }
    let mut corr = Vec::new();
    let mut best = (0., 0);
    for (i, window) in edges.windows(n).enumerate() {
        let e = window[n - 1] as f64;
        total += e;
        sum2 += e * e;
        let denom = ((sum2 - total * total / n as f64).max(0.) * energy as f64).sqrt();
        let mut dot = [0f32; 8];
        for (a, b) in window.chunks_exact(8).zip(ruler.chunks_exact(8)) {
            for k in 0..8 {
                dot[k] += a[k] * b[k];
            }
        }
        let tail = (n / 8 * 8..n).map(|j| window[j] * ruler[j]).sum::<f32>();
        let score = if denom > 0. {
            (dot.iter().sum::<f32>() + tail) as f64 / denom
        } else {
            0.
        };
        let shift = i as i32 - radius;
        if score > best.0 {
            best = (score, shift);
        }
        corr.push((score, shift));
        let e = window[0] as f64;
        total -= e;
        sum2 -= e * e;
    }
    // Ignore the same anti-aliased peak's immediate neighbours, not an
    // alternative registration. Preserve the fine pass's correlation gate.
    let halo = (span / reference.len() as f64).round().max(1.) as i32 + blur as i32;
    if best.0 < 0.60
        || best.1.abs() == radius
        || corr
            .iter()
            .any(|&(score, dx)| (dx - best.1).abs() > halo && best.0 - score < 0.10)
    {
        return None;
    }
    Some(best.1)
}
