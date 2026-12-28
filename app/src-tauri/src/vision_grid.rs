//! Fit two regular families of narrow separator lines in source pixels.
//! The layout prior bounds the search, but does not choose the phase, pitch,
//! or final rectangle. Every line must contribute, including the two ends.
use super::{Rect, COLS, ROWS};
use image::RgbaImage;

pub(super) struct Grid {
    pub rect: Rect,
    pub complete: bool,
    pub distributed: bool,
}

pub(super) fn stripe(frame: &RgbaImage, vertical: bool, at: u32, along: u32, flank: u32) -> i32 {
    let pixel = |x| {
        if vertical {
            frame.get_pixel(x, along)
        } else {
            frame.get_pixel(along, x)
        }
    };
    let (a, b, c) = (pixel(at - flank), pixel(at), pixel(at + flank));
    // A light or dark line has a peak/trough relative to BOTH sides. A
    // single background transition or a broad straight shadow is not a line.
    (0..3)
        .map(|k| {
            let l = i32::from(b[k]) - i32::from(a[k]);
            let r = i32::from(b[k]) - i32::from(c[k]);
            l.min(r).max((-l).min(-r)).max(0)
        })
        .sum::<i32>()
        / 3
}

// An open tile can displace a separator by one pixel along part of its
// length. Both positions must independently win at least one segment with
// the same 2/3 support used by the grid check. Never cherry-pick pixels.
fn split_strength(
    transects: &[u32],
    segments: usize,
    positions: [u32; 2],
    sample: impl Fn(u32, &[u32]) -> (usize, i32),
) -> Option<(usize, i32)> {
    let mut support = [false; 2];
    let (mut hits, mut energy) = (0, 0);
    for i in 0..segments {
        let lines =
            &transects[i * transects.len() / segments..(i + 1) * transects.len() / segments];
        let pair = positions.map(|p| sample(p, lines));
        let winner = usize::from(pair[1] > pair[0]);
        let (count, sum) = pair[winner];
        if count * 3 >= lines.len() * 2 && pair[0].0 != pair[1].0 {
            support[winner] = true;
        }
        hits += count;
        energy += sum;
    }
    (support == [true; 2]).then_some((hits, energy))
}

fn fit_axis(frame: &RgbaImage, seed: Rect, vertical: bool, flank: u32) -> Option<(f64, f64, Vec<u32>)> {
    let (n, m, start, across, pitch, limit, breadth) = if vertical {
        (
            COLS,
            ROWS,
            seed.x,
            seed.y,
            seed.w / COLS as f64,
            frame.width(),
            frame.height(),
        )
    } else {
        (
            ROWS,
            COLS,
            seed.y,
            seed.x,
            seed.h / ROWS as f64,
            frame.height(),
            frame.width(),
        )
    };
    let radius = (pitch * 0.75).round();
    let lo = (start - radius).max(flank as f64) as u32;
    let hi =
        (start + n as f64 * pitch + radius).min(f64::from(limit) - f64::from(flank) - 1.) as u32;
    if lo >= hi || pitch < 8. {
        return None;
    }
    // 64 transects cover multiple rows/columns and skip the panel border.
    let transects: [u32; 64] = std::array::from_fn(|i| {
        (across + pitch * (0.2 + (m as f64 - 0.4) * i as f64 / 63.))
            .round()
            .clamp(0., f64::from(breadth - 1)) as u32
    });
    let sample = |at, lines: &[u32]| {
        let (mut hits, mut energy) = (0, 0);
        for &along in lines {
            let s = stripe(frame, vertical, at, along, flank);
            hits += usize::from(s >= 6);
            energy += s.min(40);
        }
        (hits, energy)
    };
    let score = |(hits, energy): (usize, i32)| hits as f64 * f64::from(energy) / (64. * 64.);
    let scores: Vec<f64> = (lo..=hi).map(|at| score(sample(at, &transects))).collect();
    let peaks: Vec<u32> = (lo + 1..hi)
        .filter(|at| {
            let i = (at - lo) as usize;
            scores[i] >= 4. && scores[i] >= scores[i - 1] && scores[i] > scores[i + 1]
        })
        .collect();
    let mut best = None;
    let mut best_score = 0.;
    let mut split = None;
    let mut split_score = 0.;
    for &a in peaks
        .iter()
        .filter(|&&p| (f64::from(p) - start).abs() <= radius)
    {
        for &b in peaks
            .iter()
            .filter(|&&p| (f64::from(p) - start - n as f64 * pitch).abs() <= radius)
        {
            let step = (f64::from(b) - f64::from(a)) / n as f64;
            if !(0.75..=1.25).contains(&(step / pitch)) {
                continue;
            }
            let tol = (step / 48.).round().max(1.) as u32;
            let mut lines = Vec::with_capacity(n + 1);
            let mut total = 0.;
            let mut missing = None;
            for k in 0..=n {
                let e = (f64::from(a) + k as f64 * step).round() as u32;
                let at = (e.saturating_sub(tol).max(lo)..=(e + tol).min(hi)).max_by(|p, q| {
                    scores[(p - lo) as usize].total_cmp(&scores[(q - lo) as usize])
                })?;
                let score = scores[(at - lo) as usize];
                if score < 4. {
                    if missing.is_some() || k == 0 || k == n || best.is_some() {
                        break;
                    }
                    missing = Some((e, at));
                } else {
                    total += score;
                }
                lines.push(at);
            }
            if lines.len() != n + 1 {
                continue;
            }
            if let Some((expected, at)) = missing {
                // Use a split interior line only when no single-phase grid fits.
                for other in [at - 1, at + 1] {
                    if !(lo..=hi).contains(&other) || expected.abs_diff(other) > tol {
                        continue;
                    }
                    let Some(s) = split_strength(&transects, m, [at, other], sample).map(score)
                    else {
                        continue;
                    };
                    if s >= 4. && total + s > split_score {
                        split_score = total + s;
                        split = Some(lines.clone());
                    }
                }
            } else if total > best_score {
                best_score = total;
                best = Some(lines);
            }
        }
    }
    let lines = best.or(split)?;
    // Subpixel pitch from all n+1 observed line centers, not two rounded endpoints.
    let mid = n as f64 / 2.;
    let mean = lines.iter().map(|&p| f64::from(p)).sum::<f64>() / (n + 1) as f64;
    let pitch = lines
        .iter()
        .enumerate()
        .map(|(i, &p)| (i as f64 - mid) * (f64::from(p) - mean))
        .sum::<f64>()
        / (0..=n).map(|i| (i as f64 - mid).powi(2)).sum::<f64>();
    Some((mean - mid * pitch, pitch, lines))
}

pub(super) fn measure(frame: &RgbaImage, seed: Rect) -> Option<Grid> {
    // When a narrow outside seam abuts a broad bevel the rounded-up
    // probe can land beyond the bevel. Try the adjacent smaller raster
    // radius for the *entire* grid, never pick a strength per line.
    let sample = seed.w / COLS as f64 / super::PATCH_SIZE as f64;
    let normal = sample.round().max(2.) as u32;
    let narrow = sample.floor().max(2.) as u32;
    let primary = measure_with(frame, seed, normal);
    if normal == narrow || primary.as_ref().is_some_and(|g| g.distributed) {
        return primary;
    }
    measure_with(frame, seed, narrow).filter(|g| g.distributed).or(primary)
}

fn measure_with(frame: &RgbaImage, seed: Rect, flank: u32) -> Option<Grid> {
    let (x, dx, xs) = fit_axis(frame, seed, true, flank)?;
    let (y, dy, ys) = fit_axis(frame, seed, false, flank)?;
    if !(0.95..=1.05).contains(&(dx / dy)) {
        return None;
    }
    let rect = Rect {
        x,
        y,
        w: dx * COLS as f64,
        h: dy * ROWS as f64,
    };
    // A panel over the middle can leave all the *projected* lines visible
    // around it. Test the segments enclosing individual squares as well.
    let segment = |vertical, at, lo, hi| {
        if at < flank
            || at + flank
                >= if vertical {
                    frame.width()
                } else {
                    frame.height()
                }
        {
            return false;
        }
        let hits = (0..12)
            .filter(|i| {
                let t = (f64::from(*i) + 0.5) / 12.;
                let along = (f64::from(lo) + t * f64::from(hi - lo)).round() as u32;
                stripe(frame, vertical, at, along, flank) >= 6
            })
            .count();
        hits >= 8
    };
    let vs: Vec<Vec<_>> = ys
        .windows(2)
        .map(|row| {
            xs.iter()
                .map(|&at| segment(true, at, row[0], row[1]))
                .collect()
        })
        .collect();
    let hs: Vec<Vec<_>> = ys
        .iter()
        .map(|&at| {
            xs.windows(2)
                .map(|col| segment(false, at, col[0], col[1]))
                .collect()
        })
        .collect();
    let sides: [[usize; COLS]; ROWS] = std::array::from_fn(|r| {
        std::array::from_fn(|c| {
            [vs[r][c], vs[r][c + 1], hs[r][c], hs[r + 1][c]]
                .into_iter()
                .filter(|v| *v)
                .count()
        })
    });
    // A revealed cell may lose its own borders, so isolated gaps are legal.
    // A contiguous two-by-two hole no longer has evidence of the board in
    // its interior (e.g. a popup surrounded by intact outer separators).
    let hole = (0..ROWS - 1).any(|r| {
        (0..COLS - 1).any(|c| {
            [
                sides[r][c],
                sides[r][c + 1],
                sides[r + 1][c],
                sides[r + 1][c + 1],
            ]
            .into_iter()
            .all(|n| n < 2)
        })
    });
    Some(Grid {
        rect,
        complete: sides.iter().flatten().all(|&n| n == 4),
        distributed: !hole
            && sides.iter().flatten().filter(|&&n| n >= 2).count() >= ROWS * COLS / 2,
    })
}
