//! Recover raster phase when the conventional beveled grid uses the layout
//! prior for its pitch. Never substitute this prior for a printed grid fit.
use super::{initial::has_inset_frame, Patch, Rect, CELL_COUNT};
use image::RgbaImage;

// Axis projections of RGB edges on a covered board. Neither colour nor
// the contents of any individual tile can be reconstructed from them.
const RULER: &[u8; 936 + 520] = include_bytes!("bevel.edges");

pub(super) fn refine(frame: &RgbaImage, board: Rect) -> Rect {
    let (xs, ys) = RULER.split_at(936);
    let x = axis(frame, board, xs, true);
    let y = axis(frame, board, ys, false);
    let candidate = match (x, y) {
        (Some(dx), Some(dy)) => Rect {
            x: board.x + dx,
            y: board.y + dy,
            ..board
        },
        _ => return board,
    };
    if candidate.x == board.x && candidate.y == board.y {
        return board;
    }
    // Verify three physical bevels even on a sparse board. No increase
    // in the measured-grid flag, no manufactured cover or OCR evidence.
    if (0..CELL_COUNT)
        .filter(|&i| has_inset_frame(&Patch::read(frame, candidate.cell(i))))
        .take(3)
        .count()
        == 3
    {
        candidate
    } else {
        board
    }
}

fn axis(img: &RgbaImage, board: Rect, ruler: &[u8], horizontal: bool) -> Option<f64> {
    let (start, length, across, span, limit, breadth) = if horizontal {
        (
            board.x,
            board.w,
            board.y,
            board.h,
            img.width(),
            img.height(),
        )
    } else {
        (
            board.y,
            board.h,
            board.x,
            board.w,
            img.height(),
            img.width(),
        )
    };
    if start < 1.
        || start + length >= limit as f64
        || across < 1.
        || across + span >= breadth as f64
    {
        return None;
    }
    let scale = ruler.len() as f64 / length;
    // As in grid::measure, take 64 transects. Ignore the frame edge and
    // cap contrast so a cursor or a single large highlight cannot dominate.
    let probes: [u32; 64] =
        std::array::from_fn(|i| (across + span * (i as f64 + 0.5) / 64.) as u32);
    let mut total = [0.; 5];
    let mut square = [0.; 5];
    let mut dot = [0.; 5];
    let (mut sum, mut sum2, mut n) = (0., 0., 0.);
    for at in start.round() as i32 + 4..(start + length).round() as i32 - 4 {
        let x = at as u32;
        let mut gradient = 0;
        for &y in &probes {
            let (a, b) = if horizontal {
                (img.get_pixel(x, y), img.get_pixel(x - 1, y))
            } else {
                (img.get_pixel(y, x), img.get_pixel(y, x - 1))
            };
            gradient += (0..3)
                .map(|c| a[c].abs_diff(b[c]) as u32)
                .sum::<u32>()
                .min(210);
        }
        let value = gradient as f64;
        n += 1.;
        sum += value;
        sum2 += value * value;
        // The outer offsets are competing hypotheses only. An optimum at
        // the edge of the search interval is never clamped to one pixel.
        for k in 0..5 {
            let x = (at as f64 - start + 2. - k as f64) * scale;
            let j = x as usize;
            let l = *ruler.get(j)? as f64;
            let r = *ruler.get(j + 1)? as f64;
            let q = l + (r - l) * (x - j as f64);
            total[k] += q;
            square[k] += q * q;
            dot[k] += q * value;
        }
    }
    // Normalized correlation discards brightness and contrast. Both axes
    // must exhibit a grid; on a near tie keep the existing phase.
    let mut scores = [(0., 0); 5];
    for k in 0..5 {
        let norm = ((n * sum2 - sum * sum) * (n * square[k] - total[k] * total[k])).sqrt();
        if !norm.is_finite() || norm == 0. {
            return None;
        }
        scores[k] = ((n * dot[k] - sum * total[k]) / norm, k as i32 - 2);
    }
    scores.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (score, dx) = scores[0];
    if score < 0.60 || dx.abs() > 1 {
        return None;
    }
    Some(if score - scores[1].0 >= 0.10 {
        dx as f64
    } else {
        0.
    })
}
