//! A second, physical check on whole-plate OCR. A low render scale may
//! remove the empty column between the mark and digit while leaving their
//! strokes disjoint. Never invent a dividing line through a connected stroke.
use super::{Field, Glyph, Ink, RgbaImage, LEVELS, MIN_VOTES};

fn components(ink: &Ink, threshold: f32) -> Option<[Glyph; 2]> {
    let (w, h) = (ink.w, ink.h);
    let mut pixels: Vec<_> = ink.strength.iter().map(|&x| x > threshold).collect();
    let mut parts = Vec::with_capacity(2);
    let mut todo = Vec::new();
    for i in 0..pixels.len() {
        if !pixels[i] {
            continue;
        }
        if parts.len() == 2 {
            return None; // e.g. x11, a rim through the crop, or broken strokes
        }
        let (mut left, mut right) = (i % w, i % w);
        pixels[i] = false;
        todo.push(i);
        while let Some(k) = todo.pop() {
            let (x, y) = (k % w, k / w);
            left = left.min(x);
            right = right.max(x);
            for r in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for c in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    if std::mem::take(&mut pixels[r * w + c]) {
                        todo.push(r * w + c);
                    }
                }
            }
        }
        parts.push((left, right));
    }
    parts.sort_unstable();
    let &[(a, b), (c, d)] = parts.as_slice() else {
        return None;
    };
    if b >= c {
        return None;
    }
    Some([ink.bounds(a, b + 1, threshold)?, ink.bounds(c, d + 1, threshold)?])
}

pub(crate) fn corroboration(crop: &RgbaImage) -> Option<u32> {
    let ink = Ink::new(crop, Field::Count)?;
    let mut digit = None;
    let mut votes = 0;
    for level in LEVELS {
        let Some(parts) = components(&ink, level) else {
            continue;
        };
        let Some(number) = ink.count_pair(&parts) else {
            continue;
        };
        if digit.is_some_and(|n| n != number) {
            return None;
        }
        digit = Some(number);
        votes += 1;
    }
    digit.filter(|_| votes >= MIN_VOTES)
}
