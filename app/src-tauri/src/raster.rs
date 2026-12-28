//! Bilinear reads on regular grids. Precompute each horizontal coordinate
//! once per rectangle; y only changes once per row. Do not quantize either
//! pass or alter the pixel-centre or clipping conventions of sample().
use super::{Rect, PATCH_SIZE};
use image::RgbaImage;

#[derive(Clone, Copy)]
struct Tap {
    i: usize,
    j: usize,
    fraction: f64,
}

fn tap(pos: f64, length: u32) -> Tap {
    let last = length as usize - 1;
    let pos = pos.clamp(0., last as f64);
    let i = pos as usize;
    Tap {
        i,
        j: (i + 1).min(last),
        fraction: pos - i as f64,
    }
}

fn rows(
    frame: &RgbaImage,
    xs: &[Tap],
    ys: impl Iterator<Item = f64>,
    mut write: impl FnMut([u8; 3]),
) {
    let stride = frame.width() as usize;
    let data = frame.as_raw().as_chunks::<4>().0;
    for y in ys {
        let ty = tap(y, frame.height());
        let a = &data[ty.i * stride..(ty.i + 1) * stride];
        let b = &data[ty.j * stride..(ty.j + 1) * stride];
        for &Tap { i, j, fraction: t } in xs {
            let (l, r, m, n) = (a[i], a[j], b[i], b[j]);
            write(std::array::from_fn(|k| {
                let upper = l[k] as f64 * (1. - t) + r[k] as f64 * t;
                let lower = m[k] as f64 * (1. - t) + n[k] as f64 * t;
                (upper * (1. - ty.fraction) + lower * ty.fraction).round() as u8
            }));
        }
    }
}

pub(super) fn patch(frame: &RgbaImage, rect: Rect) -> Vec<[u8; 3]> {
    let n = PATCH_SIZE as f64;
    let xs: [Tap; PATCH_SIZE] =
        std::array::from_fn(|i| tap(rect.x + (i as f64 + 0.5) * rect.w / n, frame.width()));
    let ys = (0..PATCH_SIZE).map(|i| rect.y + (i as f64 + 0.5) * rect.h / n);
    let mut rgb = Vec::with_capacity(PATCH_SIZE * PATCH_SIZE);
    rows(frame, &xs, ys, |color| rgb.push(color));
    rgb
}

pub(super) fn image(
    frame: &RgbaImage,
    width: usize,
    height: usize,
    x: impl Fn(usize) -> f64,
    y: impl Fn(usize) -> f64,
) -> RgbaImage {
    let xs: Vec<_> = (0..width).map(|i| tap(x(i), frame.width())).collect();
    let mut bytes = Vec::with_capacity(4 * width * height);
    rows(frame, &xs, (0..height).map(y), |[r, g, b]| {
        bytes.extend_from_slice(&[r, g, b, 255])
    });
    RgbaImage::from_raw(width as u32, height as u32, bytes).unwrap()
}

// OR and AND are separable. Reduce three rows to one strip, then apply
// the same operation horizontally with the original replicated borders.
pub(super) fn morph(mask: &[bool], w: usize, h: usize, dilate: bool) -> Vec<bool> {
    let mut out = vec![false; mask.len()];
    let mut strip = vec![false; w];
    let combine = |a: bool, b: bool, c: bool| if dilate { a | b | c } else { a & b & c };
    let row = |y: usize| &mask[y * w..(y + 1) * w];
    for y in 0..h {
        let (a, b, c) = (row(y.saturating_sub(1)), row(y), row((y + 1).min(h - 1)));
        for x in 0..w {
            strip[x] = combine(a[x], b[x], c[x]);
        }
        let dest = &mut out[y * w..(y + 1) * w];
        for x in 0..w {
            dest[x] = combine(
                strip[x.saturating_sub(1)],
                strip[x],
                strip[(x + 1).min(w - 1)],
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subpixel_samples_match_to_the_byte_at_borders_and_interior() {
        let src = RgbaImage::from_fn(83, 57, |x, y| {
            image::Rgba([(x * 7) as u8, (y * 13) as u8, (x * y) as u8, 0])
        });
        for phase in [-1.5, -0.51, 0., 0.49, 0.5, 1.25] {
            let r = Rect {
                x: phase,
                y: -phase,
                w: 83.2,
                h: 56.75,
            };
            for (i, p) in patch(&src, r).into_iter().enumerate() {
                let x = r.x + ((i % PATCH_SIZE) as f64 + 0.5) * r.w / PATCH_SIZE as f64;
                let y = r.y + ((i / PATCH_SIZE) as f64 + 0.5) * r.h / PATCH_SIZE as f64;
                assert_eq!(p, super::super::sample(&src, x, y));
            }
        }
    }

    #[test]
    fn binary_extrema_match_full_neighbourhoods() {
        for (w, h) in [(1, 1), (1, 9), (8, 1), (3, 3), (154, 124), (576, 320)] {
            for dilate in [false, true] {
                let a: Vec<bool> = (0..w * h)
                    .map(|n| ((n * 7 + n / 11) % 19 < 3) == dilate)
                    .collect();
                let b = morph(&a, w, h, dilate);
                for (i, v) in b.into_iter().enumerate() {
                    let (x, y) = (i % w, i / w);
                    let found = (y.saturating_sub(1)..=(y + 1).min(h - 1)).any(|r| {
                        (x.saturating_sub(1)..=(x + 1).min(w - 1)).any(|c| a[r * w + c] == dilate)
                    });
                    assert_eq!(v, found == dilate);
                }
            }
        }
    }
}
